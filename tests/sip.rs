//! The SIP side: every way a ring can end.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{FakePhone, header, reply, ring_until_cancel};
use sipring::sip::{CallResult, Control, SipClient};
use tokio::sync::watch;
use tokio::time::Instant;

fn client(phone: &FakePhone) -> SipClient {
    SipClient {
        target_user: "**610".into(),
        target_host: "127.0.0.1".into(),
        target_port: phone.port,
        caller_name: "Klingel (Haustür)".into(),
        caller_user: "#107#1".into(),
        local_port: 0,
        advertised_host: None,
        invite_retransmit_interval: Duration::from_millis(50),
    }
}

async fn ring(client: &SipClient, millis: u64) -> CallResult {
    let (_control, commands) = watch::channel(Control::default());
    client
        .ring(Duration::from_millis(millis), commands, |_| {})
        .await
}

#[tokio::test]
async fn rings_and_cancels_cleanly() {
    let phone = FakePhone::ringing().await;
    let states = Arc::new(Mutex::new(Vec::new()));
    let log = states.clone();
    let (_control, commands) = watch::channel(Control::default());

    let result = client(&phone)
        .ring(Duration::from_millis(200), commands, move |s| {
            log.lock().unwrap().push(s)
        })
        .await;

    assert_eq!(result, CallResult::Completed);
    assert_eq!(
        *states.lock().unwrap(),
        ["CONNECTING", "RINGING", "CANCELING", "TERMINATED"]
    );
    let (invite, cancel) = (
        phone.wait_for("INVITE").await,
        phone.wait_for("CANCEL").await,
    );
    for name in ["Via", "From", "To", "Call-ID"] {
        assert_eq!(header(&invite, name), header(&cancel, name));
    }
    assert_eq!(header(&cancel, "CSeq"), "1 CANCEL");
    let ack = phone.wait_for("ACK").await;
    assert_eq!(header(&ack, "Via"), header(&invite, "Via"));
    assert!(header(&ack, "To").ends_with(";tag=gig1"));
}

#[tokio::test]
async fn invite_shows_the_caller_only_in_from() {
    let phone = FakePhone::ringing().await;
    ring(&client(&phone), 50).await;

    let invite = phone.wait_for("INVITE").await;
    assert!(
        invite.starts_with("INVITE sip:**610@127.0.0.1 SIP/2.0\r\nVia: SIP/2.0/UDP 127.0.0.1:")
    );
    assert!(
        header(&invite, "From").starts_with("\"Klingel (Haustür)\" <sip:#107#1@127.0.0.1>;tag=")
    );
    // The N670 prefers these over From and then shows no number
    assert!(!invite.contains("P-Asserted-Identity") && !invite.contains("Remote-Party-ID"));
    assert!(invite.ends_with("Content-Length: 0\r\n\r\n"));
    assert_eq!(invite.matches("\r\n\r\n").count(), 1);
}

#[tokio::test]
async fn caller_name_cannot_break_the_message() {
    let phone = FakePhone::ringing().await;
    let mut client = client(&phone);
    client.caller_name = "The \"Door\"\r\nX-Evil: 1".into();
    ring(&client, 50).await;

    let invite = phone.wait_for("INVITE").await;
    assert!(header(&invite, "From").starts_with(r#""The \"Door\"X-Evil: 1" <sip:"#));
}

#[tokio::test]
async fn invite_is_repeated_until_the_phone_answers() {
    let mut invites = 0;
    let phone = FakePhone::start(move |message| {
        invites += u32::from(message.starts_with("INVITE "));
        if invites < 3 {
            vec![]
        } else {
            ring_until_cancel(message)
        }
    })
    .await;

    assert_eq!(ring(&client(&phone), 100).await, CallResult::Completed);
    assert!(phone.requests("INVITE").len() >= 3);
}

#[tokio::test]
async fn responses_of_another_call_are_ignored() {
    let phone = FakePhone::start(|message| {
        let mut responses = ring_until_cancel(message);
        if message.starts_with("INVITE ") {
            let stale = reply(message, "486 Busy Here", "old", None)
                .replace(header(message, "Call-ID"), "sipring-stale123");
            responses.insert(0, stale);
        }
        responses
    })
    .await;

    assert_eq!(ring(&client(&phone), 100).await, CallResult::Completed);
}

#[tokio::test]
async fn answered_calls_get_ack_and_bye() {
    // Answered right away, and answered while it rings
    for with_ringing in [false, true] {
        let phone = FakePhone::start(move |message| {
            if message.starts_with("INVITE ") {
                let mut responses = vec![reply(message, "200 OK", "gig2", None)];
                if with_ringing {
                    responses.insert(0, reply(message, "180 Ringing", "", None));
                }
                responses
            } else if message.starts_with("BYE ") {
                vec![reply(message, "200 OK", "", None)]
            } else {
                vec![]
            }
        })
        .await;

        assert_eq!(ring(&client(&phone), 3000).await, CallResult::Answered);
        let (ack, bye) = (phone.wait_for("ACK").await, phone.wait_for("BYE").await);
        assert!(
            header(&ack, "To").ends_with(";tag=gig2") && header(&bye, "To").ends_with(";tag=gig2")
        );
        assert_eq!(header(&ack, "CSeq"), "1 ACK");
        assert_eq!(header(&bye, "CSeq"), "2 BYE");
        assert!(phone.requests("CANCEL").is_empty());
    }
}

#[tokio::test]
async fn answered_while_cancelling() {
    let phone = FakePhone::start(|message| {
        if message.starts_with("CANCEL ") {
            vec![reply(message, "200 OK", "gig3", Some("1 INVITE"))]
        } else if message.starts_with("BYE ") {
            vec![reply(message, "200 OK", "", None)]
        } else {
            ring_until_cancel(message)
        }
    })
    .await;

    assert_eq!(ring(&client(&phone), 50).await, CallResult::Answered);
    assert!(header(&phone.wait_for("BYE").await, "To").ends_with(";tag=gig3"));
}

#[tokio::test]
async fn rejected_calls_end_the_ring() {
    let cases = [
        ("486 Busy Here", CallResult::Busy, CallResult::Busy),
        ("600 Busy Everywhere", CallResult::Busy, CallResult::Busy),
        ("603 Decline", CallResult::Busy, CallResult::Busy),
        // Before it rings this is a failure, later nobody answered
        (
            "480 Temporarily Unavailable",
            CallResult::Error,
            CallResult::Timeout,
        ),
        (
            "408 Request Timeout",
            CallResult::Error,
            CallResult::Timeout,
        ),
        ("500 Server Error", CallResult::Error, CallResult::Error),
    ];
    for (status, at_once, while_ringing) in cases {
        for (with_ringing, expected) in [(false, at_once), (true, while_ringing)] {
            let phone = FakePhone::start(move |message| {
                if !message.starts_with("INVITE ") {
                    return vec![];
                }
                let mut responses = vec![reply(message, status, "gig4", None)];
                if with_ringing {
                    responses.insert(0, reply(message, "180 Ringing", "", None));
                }
                responses
            })
            .await;

            assert_eq!(
                ring(&client(&phone), 3000).await,
                expected,
                "{status} {with_ringing}"
            );
            assert!(header(&phone.wait_for("ACK").await, "To").ends_with(";tag=gig4"));
            assert_eq!(phone.requests("ACK").len(), 1);
            assert!(phone.requests("CANCEL").is_empty());
        }
    }
}

#[tokio::test]
async fn rejection_during_cancel_is_acknowledged() {
    let phone = FakePhone::start(|message| {
        if message.starts_with("CANCEL ") {
            vec![
                reply(message, "486 Busy Here", "gig5", Some("1 INVITE")),
                reply(message, "481 No such call", "", None),
            ]
        } else {
            ring_until_cancel(message)
        }
    })
    .await;

    let start = Instant::now();
    assert_eq!(ring(&client(&phone), 50).await, CallResult::Completed);
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(header(&phone.wait_for("ACK").await, "To").ends_with(";tag=gig5"));
    assert_eq!(phone.requests("ACK").len(), 1);
}

#[tokio::test]
async fn cancel_and_extend_work_while_ringing() {
    let phone = FakePhone::ringing().await;
    let client = client(&phone);

    let (control, commands) = watch::channel(Control::default());
    let start = Instant::now();
    let (result, ()) = tokio::join!(
        client.ring(Duration::from_secs(30), commands, |_| {}),
        async {
            phone.wait_for("INVITE").await;
            control.send_modify(|c| c.cancel = true);
        }
    );
    assert_eq!(result, CallResult::Cancelled);
    assert!(start.elapsed() < Duration::from_secs(2));

    let (control, commands) = watch::channel(Control::default());
    let start = Instant::now();
    let (result, ()) = tokio::join!(
        client.ring(Duration::from_millis(200), commands, |_| {}),
        async {
            control.send_modify(|c| c.ring_until = Some(start + Duration::from_millis(600)));
        }
    );
    assert_eq!(result, CallResult::Completed);
    assert!(start.elapsed() >= Duration::from_millis(600));
}

#[tokio::test]
async fn two_rings_can_share_a_local_port() {
    let phone = FakePhone::ringing().await;
    let free = std::net::UdpSocket::bind("0.0.0.0:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut client = client(&phone);
    client.local_port = free;

    let results = tokio::join!(ring(&client, 200), ring(&client, 200));

    assert_eq!(results, (CallResult::Completed, CallResult::Completed));
    let via: std::collections::HashSet<_> = phone
        .requests("INVITE")
        .iter()
        .map(|m| header(m, "Via").split(';').next().unwrap().to_owned())
        .collect();
    assert_eq!(via.len(), 2);
    assert!(via.contains(&format!("SIP/2.0/UDP 127.0.0.1:{free}")));
    assert!(!via.iter().any(|v| v.ends_with(":0")));
}
