//! The signal inbox port: a webhook route's only view of what keeps a
//! signal and acts on it (ADR 0002 §1, §15). A route authenticates a
//! delivery, reads its body and hands the signal to its [`SignalInbox`];
//! what the inbox answers is what the route acknowledges, and a delivery
//! the inbox could not record is never acknowledged.
//!
//! [`WebhookRoutes`] is what selects the profile: each profile's webhook
//! token, the secret its URL carries. A route holds the tokens' digests
//! and never a token, and the inbox is handed the profile, never the token
//! (`docs/webhook-admission.md`).

use std::collections::HashMap;
use std::fmt;
use std::time::Instant;

use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::model::execution::SignalRecord;
use crate::model::futures::{Delivery, ExternalSignal, ProfileId};

/// Records the deliveries a webhook route takes.
///
/// A call blocks on the store, so a route makes it on a thread that may
/// wait, and many routes' requests make it at once.
pub trait SignalInbox: Send + Sync {
    /// Records one delivery of `signal` for `profile`, the profile the
    /// delivery's URL selected, with `payload`, the canonical payload the
    /// signal's hash names, and answers what the delivery was to the
    /// inbox with the signal's record as it stands.
    ///
    /// An `Ok` is a durable commit the inbox can prove: the record it
    /// wrote, or the one it found under the signal's ID. Every wait of the
    /// call ends by `deadline`, and a call that cannot prove its record by
    /// then answers [`InboxError::NotRecorded`], whatever became of its
    /// write: the sender delivers again, and the same delivery again is a
    /// duplicate.
    fn deliver(
        &self,
        profile: &ProfileId,
        signal: &ExternalSignal,
        payload: &str,
        deadline: Instant,
    ) -> Result<Delivered, InboxError>;
}

/// What a delivery was to its profile's inbox, and the signal's record as
/// the inbox holds it: the first delivery's, whichever this one was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Delivered {
    pub delivery: Delivery,
    pub record: SignalRecord,
}

impl Delivered {
    /// The state the delivery is answered with: the signal's own for its
    /// first delivery, `duplicate` for one already recorded, and
    /// `rejected` for a conflict.
    pub const fn answered(&self) -> &'static str {
        self.record.state().answered(self.delivery)
    }
}

/// Why an inbox did not record a delivery. Neither is the delivery's
/// fault, so neither is acknowledged: the sender delivers again.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum InboxError {
    /// The route selects a profile the store does not hold: the host's
    /// routes and its store disagree.
    #[error("the webhook route selects profile {0}, and the store holds no such profile")]
    UnknownProfile(ProfileId),

    /// The delivery is not known to be recorded: the store could not be
    /// reached or ran out of time, or a write lost its answer and its
    /// record was not found. `reason` is for the operator's log, and may
    /// name the store.
    #[error("the delivery was not recorded: {reason}")]
    NotRecorded { reason: String },
}

/// A webhook token that selects no profile, which [`WebhookRoutes::with`]
/// refuses. It names the profile and never holds the token.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum InvalidWebhookRoute {
    #[error(
        "profile {0}'s webhook token is not {min} to {max} characters of A-Z, a-z, 0-9, - and \
         _: write 32 random bytes as URL-safe base64 without padding",
        min = WebhookRoutes::MIN_TOKEN_CHARS,
        max = WebhookRoutes::MAX_TOKEN_CHARS
    )]
    Token(ProfileId),

    #[error("profile {0} is given two webhook tokens, and a profile has one")]
    TwoTokens(ProfileId),

    #[error("profiles {0} and {1} are given the same webhook token, and each has its own")]
    SharedToken(ProfileId, ProfileId),
}

/// The profiles a webhook route answers for, each by its token: the one
/// secret a delivery's URL carries, which selects the profile and proves
/// nothing else (ADR 0002 §9, §15).
///
/// It keeps each token's SHA-256 and never the token, and finds a profile
/// by the digest of what a delivery sent, so how long a lookup takes says
/// nothing of how much of a token was right.
#[derive(Clone, Default)]
pub struct WebhookRoutes {
    profiles: HashMap<[u8; 32], ProfileId>,
}

impl WebhookRoutes {
    /// The fewest characters a token has: 32 of the 64 it may be written
    /// in are 192 bits, which no one guesses.
    pub const MIN_TOKEN_CHARS: usize = 32;

    /// The most characters a token has.
    pub const MAX_TOKEN_CHARS: usize = 128;

    /// Routes for no profile yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// The same routes and `profile`'s, selected by `token`. Refuses a
    /// token that is not 32 to 128 of `A-Z`, `a-z`, `0-9`, `-` and `_`,
    /// which a URL's path carries as written, a second token for one
    /// profile, and one token for two.
    pub fn with(mut self, profile: ProfileId, token: &str) -> Result<Self, InvalidWebhookRoute> {
        let length = Self::MIN_TOKEN_CHARS..=Self::MAX_TOKEN_CHARS;
        let written = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_';
        if !length.contains(&token.len()) || !token.bytes().all(written) {
            return Err(InvalidWebhookRoute::Token(profile));
        }
        if self.profiles.values().any(|held| held == &profile) {
            return Err(InvalidWebhookRoute::TwoTokens(profile));
        }
        if let Some(held) = self.profiles.get(&digest(token)) {
            return Err(InvalidWebhookRoute::SharedToken(held.clone(), profile));
        }
        self.profiles.insert(digest(token), profile);
        Ok(self)
    }

    /// The profile `token` selects, or `None` for a token of no profile.
    pub fn profile(&self, token: &str) -> Option<&ProfileId> {
        self.profiles.get(&digest(token))
    }

    /// Every profile with a route, by ID.
    pub fn profiles(&self) -> Vec<&ProfileId> {
        let mut profiles: Vec<&ProfileId> = self.profiles.values().collect();
        profiles.sort();
        profiles
    }

    /// Whether no profile has a route.
    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }
}

fn digest(token: &str) -> [u8; 32] {
    Sha256::digest(token).into()
}

/// Shows the profiles, and never a token or its digest.
impl fmt::Debug for WebhookRoutes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebhookRoutes")
            .field("profiles", &self.profiles())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: &str = "kept-to-the-first-profile-alone-abcdefgh";
    const SWING: &str = "kept-to-the-other-profile-alone-abcdefgh";

    fn profile(id: &str) -> ProfileId {
        ProfileId::new(id).expect("a profile id")
    }

    #[test]
    fn a_token_selects_its_own_profile_and_any_other_text_none() {
        let routes = WebhookRoutes::new()
            .with(profile("main"), MAIN)
            .and_then(|routes| routes.with(profile("swing"), SWING))
            .expect("two routes");
        assert_eq!(routes.profile(MAIN), Some(&profile("main")));
        assert_eq!(routes.profile(SWING), Some(&profile("swing")));
        assert_eq!(routes.profiles(), [&profile("main"), &profile("swing")]);
        let others = [
            String::new(),
            "main".to_string(),
            MAIN[1..].to_string(),
            format!("{MAIN}a"),
            MAIN.to_uppercase(),
        ];
        for (at, other) in others.iter().enumerate() {
            assert_eq!(routes.profile(other), None, "text {at}");
        }
        assert!(WebhookRoutes::new().is_empty());
        assert!(!routes.is_empty());
    }

    #[test]
    fn a_token_is_32_to_128_characters_a_urls_path_carries_as_written() {
        let taken = |token: &str| WebhookRoutes::new().with(profile("main"), token).is_ok();
        assert!(taken(&"a".repeat(32)));
        assert!(taken(&"Z".repeat(128)));
        assert!(taken(
            "0123456789-_ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"
        ));
        for refused in [
            "a".repeat(31),
            "a".repeat(129),
            String::new(),
            format!("{}/", "a".repeat(32)),
            format!("{}%2F", "a".repeat(32)),
            format!("{} ", "a".repeat(32)),
            format!("{}é", "a".repeat(32)),
            format!("{}=", "a".repeat(43)),
        ] {
            assert_eq!(
                WebhookRoutes::new().with(profile("main"), &refused).err(),
                Some(InvalidWebhookRoute::Token(profile("main"))),
                "{} characters",
                refused.len()
            );
        }
    }

    #[test]
    fn a_profile_has_one_token_and_a_token_one_profile() {
        let routes = WebhookRoutes::new()
            .with(profile("main"), MAIN)
            .expect("a route");
        assert_eq!(
            routes.clone().with(profile("main"), SWING).err(),
            Some(InvalidWebhookRoute::TwoTokens(profile("main")))
        );
        assert_eq!(
            routes.with(profile("swing"), MAIN).err(),
            Some(InvalidWebhookRoute::SharedToken(
                profile("main"),
                profile("swing")
            ))
        );
    }

    #[test]
    fn neither_the_routes_nor_a_refusal_show_a_token() {
        let routes = WebhookRoutes::new()
            .with(profile("main"), MAIN)
            .expect("a route");
        let shown = format!("{routes:?}");
        assert!(shown.contains("main"), "{shown}");
        assert!(!shown.contains(MAIN), "{shown}");
        let short = "too-short-to-be-a-token";
        let refusal = WebhookRoutes::new()
            .with(profile("main"), short)
            .expect_err("refused");
        let shown = format!("{refusal} {refusal:?}");
        assert!(!shown.contains(short), "{shown}");
        assert!(shown.contains("32 to 128 characters"), "{shown}");
    }
}
