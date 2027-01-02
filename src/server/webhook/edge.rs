//! What a webhook listener takes from the TLS edge in front of it. The
//! edge ends TLS, verifies the sender's client certificate against the
//! authorities its operator trusts, and forwards the verified
//! certificate's subject in one header, which it sets itself whatever the
//! sender sent. The listener takes a delivery only with that header, once,
//! holding a subject of the sender it expects: a delivery that reached it
//! any other way carries none, and is refused before its URL is read.
//!
//! The header proves nothing by itself. Whoever reaches the listener can
//! write it, so the listener is bound where only its edge reaches it
//! (`docs/webhook-admission.md`).

use std::fmt;

use axum::http::{HeaderMap, HeaderName};
use thiserror::Error;

use super::subject::{Subject, kind_of};

/// An edge rule that cannot be held, which [`EdgeRule::new`] refuses.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum InvalidEdgeRule {
    #[error("`{0}` is not a header's name")]
    Header(String),

    #[error(
        "`{0}` is not an attribute of a certificate's subject: name one as its edge writes it, \
         such as `O`, or by its object identifier"
    )]
    Attribute(String),

    #[error("the subject's `{0}` is to be empty, which no certificate's is")]
    EmptyValue(String),

    #[error("the rule names `{0}` twice, and a subject is held to one value of it")]
    Twice(String),

    #[error("the rule names no attribute, and would take any certificate its edge verified")]
    NoAttribute,
}

/// Why a delivery is not its edge's: what the listener logs and counts,
/// and never tells the sender.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Unverified {
    /// No subject was forwarded: the delivery did not come through the
    /// edge, or the edge verified no certificate.
    Missing,
    /// The header came more than once: something before the listener
    /// added one and did not replace the sender's.
    Repeated,
    /// The header holds no distinguished name.
    Unreadable,
    /// The certificate is verified, and is another sender's.
    AnotherSubject,
}

impl Unverified {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "no subject was forwarded",
            Self::Repeated => "the subject was forwarded more than once",
            Self::Unreadable => "the forwarded subject is no distinguished name",
            Self::AnotherSubject => "the certificate is another sender's",
        }
    }
}

/// The header an edge forwards a verified certificate's subject in, and
/// what the subject must hold.
#[derive(Clone, PartialEq, Eq)]
pub struct EdgeRule {
    header: HeaderName,
    /// Each attribute's kind, as [`kind_of`] gives it, and its value.
    subject: Vec<(String, String)>,
}

impl EdgeRule {
    /// The header the reference edge forwards the subject in
    /// (`deploy/edge/haproxy.cfg`).
    pub const SUBJECT_HEADER: &'static str = "x-client-cert-subject";

    /// The organization of the certificate TradingView presents, which its
    /// documentation says to rely on: the certificate's other names may
    /// change when it is renewed (`docs/futures-venues.md`).
    pub const TRADINGVIEW_ORGANIZATION: &'static str = "TradingView, Inc.";

    /// The rule for TradingView's deliveries behind the reference edge:
    /// the subject in [`EdgeRule::SUBJECT_HEADER`], with the organization
    /// [`EdgeRule::TRADINGVIEW_ORGANIZATION`].
    pub fn tradingview() -> Self {
        Self {
            header: HeaderName::from_static(Self::SUBJECT_HEADER),
            subject: vec![(
                "2.5.4.10".to_string(),
                Self::TRADINGVIEW_ORGANIZATION.to_string(),
            )],
        }
    }

    /// The rule of an edge that forwards the subject in `header`, as an
    /// RFC 4514 distinguished name, for a sender whose certificate holds
    /// each of `subject`'s attributes once, with that value: `("O",
    /// "TradingView, Inc.")`. A load balancer names its own header, such
    /// as `x-amzn-mtls-clientcert-subject`.
    pub fn new(header: &str, subject: &[(&str, &str)]) -> Result<Self, InvalidEdgeRule> {
        let name = HeaderName::try_from(header)
            .map_err(|_| InvalidEdgeRule::Header(header.to_string()))?;
        let mut held: Vec<(String, String)> = Vec::new();
        for (attribute, value) in subject {
            let kind = kind_of(attribute)
                .ok_or_else(|| InvalidEdgeRule::Attribute((*attribute).to_string()))?;
            if value.is_empty() {
                return Err(InvalidEdgeRule::EmptyValue((*attribute).to_string()));
            }
            if held.iter().any(|(other, _)| other == &kind) {
                return Err(InvalidEdgeRule::Twice((*attribute).to_string()));
            }
            held.push((kind, (*value).to_string()));
        }
        if held.is_empty() {
            return Err(InvalidEdgeRule::NoAttribute);
        }
        Ok(Self {
            header: name,
            subject: held,
        })
    }

    /// The header's name, in lowercase.
    pub fn header(&self) -> &str {
        self.header.as_str()
    }

    /// Whether `headers` are those of a delivery the edge verified as the
    /// expected sender's.
    pub(super) fn verify(&self, headers: &HeaderMap) -> Result<(), Unverified> {
        let mut forwarded = headers.get_all(&self.header).iter();
        let value = match (forwarded.next(), forwarded.next()) {
            (None, _) => return Err(Unverified::Missing),
            (Some(_), Some(_)) => return Err(Unverified::Repeated),
            (Some(value), None) => value,
        };
        let subject = value
            .to_str()
            .ok()
            .and_then(Subject::read)
            .ok_or(Unverified::Unreadable)?;
        let expected = self
            .subject
            .iter()
            .all(|(kind, value)| subject.holds(kind, value));
        expected.then_some(()).ok_or(Unverified::AnotherSubject)
    }
}

impl fmt::Debug for EdgeRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EdgeRule")
            .field("header", &self.header.as_str())
            .field("subject", &self.subject)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    const SUBJECT: &str =
        "CN=TradingView Webhooks,O=TradingView\\, Inc.,L=Westerville,ST=Ohio,C=US";

    fn headers(fields: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in fields {
            headers.append(
                HeaderName::try_from(*name).expect("a header's name"),
                HeaderValue::from_str(value).expect("a header's value"),
            );
        }
        headers
    }

    #[test]
    fn a_delivery_with_tradingviews_subject_forwarded_once_is_its_edges() {
        let rule = EdgeRule::tradingview();
        assert_eq!(rule.header(), "x-client-cert-subject");
        assert_eq!(
            rule.verify(&headers(&[(EdgeRule::SUBJECT_HEADER, SUBJECT)])),
            Ok(())
        );
        // A header's name is read in any case.
        assert_eq!(
            rule.verify(&headers(&[("X-Client-Cert-Subject", SUBJECT)])),
            Ok(())
        );
        // The certificate as renewed under other names, the organization kept.
        let renewed = "CN=Webhooks 2027,OU=Alerts,O=TradingView\\, Inc.,C=US";
        assert_eq!(
            rule.verify(&headers(&[(EdgeRule::SUBJECT_HEADER, renewed)])),
            Ok(())
        );
    }

    #[test]
    fn a_delivery_that_did_not_come_through_the_edge_is_not() {
        let rule = EdgeRule::tradingview();
        let refused = |fields: &[(&str, &str)]| rule.verify(&headers(fields)).expect_err("refused");
        assert_eq!(refused(&[]), Unverified::Missing);
        // What a sender may send in the header's place.
        assert_eq!(
            refused(&[("x-amzn-mtls-clientcert-subject", SUBJECT)]),
            Unverified::Missing
        );
        assert_eq!(
            refused(&[("x-client-cert-subject-", SUBJECT)]),
            Unverified::Missing
        );
        // An edge that added its header beside the sender's.
        assert_eq!(
            refused(&[
                (EdgeRule::SUBJECT_HEADER, SUBJECT),
                (EdgeRule::SUBJECT_HEADER, SUBJECT)
            ]),
            Unverified::Repeated
        );
        // The two as one field, as a proxy may join them.
        let joined = format!("{SUBJECT}, {SUBJECT}");
        assert_eq!(
            refused(&[(EdgeRule::SUBJECT_HEADER, &joined)]),
            Unverified::Unreadable
        );
        let joined = format!("O=Someone Else,{SUBJECT}");
        assert_eq!(
            refused(&[(EdgeRule::SUBJECT_HEADER, &joined)]),
            Unverified::AnotherSubject
        );
        for unreadable in [
            "",
            "SUCCESS",
            "TradingView, Inc.",
            "O=\"TradingView, Inc.\"",
        ] {
            assert_eq!(
                refused(&[(EdgeRule::SUBJECT_HEADER, unreadable)]),
                Unverified::Unreadable,
                "{unreadable:?}"
            );
        }
    }

    #[test]
    fn a_verified_certificate_of_another_sender_is_refused() {
        let rule = EdgeRule::tradingview();
        for other in [
            "CN=TradingView Webhooks,O=TradingView Inc.,C=US",
            "CN=TradingView\\, Inc.,O=Someone Else,C=US",
            "CN=TradingView Webhooks,OU=TradingView\\, Inc.,C=US",
            "CN=TradingView Webhooks,O=tradingview\\, inc.,C=US",
            "CN=webhook-server@tradingview.com",
        ] {
            assert_eq!(
                rule.verify(&headers(&[(EdgeRule::SUBJECT_HEADER, other)])),
                Err(Unverified::AnotherSubject),
                "{other}"
            );
        }
    }

    #[test]
    fn a_rule_names_its_edges_header_and_every_attribute_it_holds_a_subject_to() {
        let rule = EdgeRule::new(
            "X-Amzn-Mtls-Clientcert-Subject",
            &[("O", "TradingView, Inc."), ("CN", "TradingView Webhooks")],
        )
        .expect("a rule");
        assert_eq!(rule.header(), "x-amzn-mtls-clientcert-subject");
        let sent = |subject: &str| rule.verify(&headers(&[(rule.header(), subject)]));
        assert_eq!(sent(SUBJECT), Ok(()));
        assert_eq!(
            sent("CN=Webhooks 2027,O=TradingView\\, Inc."),
            Err(Unverified::AnotherSubject)
        );
        // The default header is not this rule's.
        assert_eq!(
            rule.verify(&headers(&[(EdgeRule::SUBJECT_HEADER, SUBJECT)])),
            Err(Unverified::Missing)
        );
        let same = EdgeRule::new(
            EdgeRule::SUBJECT_HEADER,
            &[("2.5.4.10", "TradingView, Inc.")],
        );
        assert_eq!(same, Ok(EdgeRule::tradingview()));
    }

    #[test]
    fn a_rule_that_cannot_be_held_is_refused() {
        let refused = |header: &str, subject: &[(&str, &str)]| {
            EdgeRule::new(header, subject).expect_err("refused")
        };
        let organization = [("O", "TradingView, Inc.")];
        assert_eq!(
            refused("a header", &organization),
            InvalidEdgeRule::Header("a header".to_string())
        );
        assert_eq!(
            refused("", &organization),
            InvalidEdgeRule::Header(String::new())
        );
        assert_eq!(refused("x-subject", &[]), InvalidEdgeRule::NoAttribute);
        assert_eq!(
            refused("x-subject", &[("o u", "A")]),
            InvalidEdgeRule::Attribute("o u".to_string())
        );
        assert_eq!(
            refused("x-subject", &[("O", "")]),
            InvalidEdgeRule::EmptyValue("O".to_string())
        );
        assert_eq!(
            refused("x-subject", &[("O", "A"), ("2.5.4.10", "B")]),
            InvalidEdgeRule::Twice("2.5.4.10".to_string())
        );
    }
}
