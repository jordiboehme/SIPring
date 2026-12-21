//! SIP messages (RFC 3261).

use uuid::Uuid;

/// The parts of a call that stay the same in every message.
pub struct Call {
    pub target_user: String,
    pub target_host: String,
    pub caller_name: String,
    pub caller_user: String,
    pub local_host: String,
    pub local_port: u16,
    pub call_id: String,
    pub from_tag: String,
    /// Branch of the INVITE. CANCEL and the ACK of an error need the same one.
    pub branch: String,
}

fn random() -> String {
    Uuid::new_v4().simple().to_string()
}

fn clean(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

impl Call {
    pub fn new(target: (&str, &str), caller: (&str, &str), local: (String, u16)) -> Self {
        Self {
            target_user: clean(target.0),
            target_host: clean(target.1),
            caller_name: clean(caller.0).replace('\\', "\\\\").replace('"', "\\\""),
            caller_user: clean(caller.1),
            local_host: local.0,
            local_port: local.1,
            call_id: format!("sipring-{}", &random()[..12]),
            from_tag: random()[..8].to_owned(),
            branch: new_branch(),
        }
    }

    /// Name and number of the caller come from `From` alone. Don't add
    /// `P-Asserted-Identity` or `Remote-Party-ID`: the Gigaset N670 prefers
    /// them and then shows no number.
    fn request(&self, method: &str, branch: &str, cseq: u32, to_tag: &str, extra: &str) -> String {
        let Self {
            target_user,
            target_host,
            caller_name,
            caller_user,
            ..
        } = self;
        let Self {
            local_host,
            local_port,
            call_id,
            from_tag,
            ..
        } = self;
        let to_tag = if to_tag.is_empty() {
            String::new()
        } else {
            format!(";tag={to_tag}")
        };
        format!(
            "{method} sip:{target_user}@{target_host} SIP/2.0\r\n\
             Via: SIP/2.0/UDP {local_host}:{local_port};branch={branch}\r\n\
             Max-Forwards: 70\r\n\
             From: \"{caller_name}\" <sip:{caller_user}@{local_host}>;tag={from_tag}\r\n\
             To: <sip:{target_user}@{target_host}>{to_tag}\r\n\
             Call-ID: {call_id}\r\n\
             CSeq: {cseq} {method}\r\n\
             {extra}Content-Length: 0\r\n\r\n"
        )
    }

    pub fn invite(&self) -> String {
        let Self {
            caller_user,
            local_host,
            local_port,
            ..
        } = self;
        let extra = format!(
            "Contact: <sip:{caller_user}@{local_host}:{local_port}>\r\nUser-Agent: SIPring\r\n"
        );
        self.request("INVITE", &self.branch, 1, "", &extra)
    }

    /// Must match the INVITE, only the method in `CSeq` is different.
    pub fn cancel(&self) -> String {
        self.request("CANCEL", &self.branch, 1, "", "")
    }

    /// ACK for an answered call, a transaction of its own.
    pub fn ack(&self, to_tag: &str) -> String {
        self.request("ACK", &new_branch(), 1, to_tag, "")
    }

    /// ACK for an error response, part of the INVITE transaction (17.1.1.3).
    pub fn ack_error(&self, to_tag: &str) -> String {
        self.request("ACK", &self.branch, 1, to_tag, "")
    }

    pub fn bye(&self, to_tag: &str) -> String {
        self.request("BYE", &new_branch(), 2, to_tag, "")
    }
}

fn new_branch() -> String {
    format!("z9hG4bK{}", &random()[..16])
}

/// The parts of a response that matter for a ring.
#[derive(Debug, PartialEq)]
pub struct Response {
    pub code: u16,
    /// Method of the request this response belongs to.
    pub method: String,
    pub call_id: String,
    pub to_tag: String,
}

impl Response {
    pub fn parse(message: &str) -> Option<Self> {
        let mut lines = message.lines();
        let code = lines
            .next()?
            .strip_prefix("SIP/2.0 ")?
            .get(..3)?
            .parse()
            .ok()?;
        let headers: Vec<_> = lines
            .take_while(|line| !line.is_empty())
            .filter_map(|line| line.split_once(':'))
            .collect();
        let header = |long: &str, short: &str| {
            let is =
                |name: &str| name.eq_ignore_ascii_case(long) || name.eq_ignore_ascii_case(short);
            headers
                .iter()
                .find(|(name, _)| is(name.trim()))
                .map_or("", |(_, value)| value.trim())
        };
        let to = header("To", "t");
        let to_tag = to
            .split(';')
            .skip(1)
            .find_map(|p| p.trim().strip_prefix("tag="));
        Some(Self {
            code,
            method: header("CSeq", "CSeq")
                .split_whitespace()
                .nth(1)
                .unwrap_or_default()
                .to_uppercase(),
            call_id: header("Call-ID", "i").to_owned(),
            to_tag: to_tag.unwrap_or_default().to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_responses() {
        let long = "SIP/2.0 180 Ringing\r\nTo: <sip:1@h;x=y>;tag=ab.c\r\nCall-ID: id@h\r\nCSeq: 1 invite\r\n\r\n";
        let short =
            "SIP/2.0 180\r\nt:<sip:1@h>;foo ; tag=ab.c\r\ni: id@h\r\ncseq:  1  INVITE\r\n\r\n";
        for message in [long, short] {
            let response = Response::parse(message).unwrap();
            assert_eq!((response.code, response.method.as_str()), (180, "INVITE"));
            assert_eq!(
                (response.call_id.as_str(), response.to_tag.as_str()),
                ("id@h", "ab.c")
            );
        }
        for broken in [
            "",
            "OPTIONS sip:1@h SIP/2.0\r\n\r\n",
            "SIP/2.0 xx",
            "SIP/2.0 1ü0",
        ] {
            assert_eq!(Response::parse(broken), None);
        }
    }
}
