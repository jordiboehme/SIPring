//! A small SIP client that can do one thing: let a phone ring.

mod client;
mod messages;

pub use client::{CallResult, Control, SipClient};
