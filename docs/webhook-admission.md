# Webhook admission

**Admission** is what happens between TradingView sending an alert and
QuantForge answering it: the delivery is authenticated, read, held to its
limits, recorded in the profile's inbox, and only then acknowledged. This
page is the contract of it: what the TLS edge verifies and forwards, what
the listener behind it takes, how long a delivery may take, what each
answer means to TradingView, and what becomes of a signal after its answer.
The pieces:

- the port, `ports::SignalInbox`, with `ports::WebhookRoutes`, the tokens
  that select a profile;
- the service behind it, `automation::InboxService`, over the execution
  store and the policy store;
- the route, `server::serve_webhooks`, on a listener of its own;
- the reference edge, [`deploy/edge/haproxy.cfg`](../deploy/edge/haproxy.cfg);
- `tests/webhook/`, which runs the route over a store of each backend as
  the controlled receiver deliveries are tried against.

It implements ADR 0002 §1, §9 and §15 (ALG-743 in the parity matrix, QUA-205)
for the requirements [automation-requirements.md](automation-requirements.md)
lists as OBS-R005 and OBS-R006, with the decisions D03 and D24 (the
automation PRD (iteration 3), §2.1 to §2.2 on p.4 and §7 on p.13). What a
payload is and what it resolves to is [signal-payload.md](signal-payload.md)'s,
what the inbox keeps is [execution-store.md](execution-store.md)'s, and what
an acknowledgement from a store means is
[storage-durability.md](storage-durability.md)'s.

**An acknowledgement means that the delivery is recorded and will not be
lost. It never means that an order exists,** or that one will: a recorded
signal is judged after its answer, and an admitted one is sized and sent by
the executor, which reports what came of it.

## Contents

- [How a delivery travels](#how-a-delivery-travels)
- [The edge](#the-edge)
- [What the listener takes from its edge](#what-the-listener-takes-from-its-edge)
- [The address and its token](#the-address-and-its-token)
- [What a delivery is held to](#what-a-delivery-is-held-to)
- [The record before the answer](#the-record-before-the-answer)
- [A commit whose answer was lost](#a-commit-whose-answer-was-lost)
- [The answers](#the-answers)
- [After the answer](#after-the-answer)
- [What is logged and counted](#what-is-logged-and-counted)
- [Hosting it](#hosting-it)
- [SQLite and PostgreSQL](#sqlite-and-postgresql)
- [What was exercised](#what-was-exercised)
- [What TradingView leaves open](#what-tradingview-leaves-open)
- [Decisions](#decisions)
- [What this leaves to later stories](#what-this-leaves-to-later-stories)

## How a delivery travels

```text
TradingView ──TLS, its client certificate──▶ the edge, port 443
                                               │  verifies the certificate,
                                               │  replaces the subject header
                                               ▼
                              the webhook listener, plain HTTP, a trusted hop
                                               │  POST /hooks/<token>
                                               ▼
                               SignalInbox ──▶ the store: one durable commit
                                               │
                                               ▼
                                     200 and a receipt, or 503
```

TradingView sends an alert's message as the body of a `POST` to the alert's
webhook URL, on port 443 over IPv4, and cancels the request after 3 seconds
([futures-venues.md](futures-venues.md#tradingview-webhooks)). It signs
nothing and sends no header of the receiver's choosing. Two things
therefore say who a delivery is from and whom it is for:

- **the client certificate TradingView presents**, which says the delivery
  came from TradingView, and not from which account or alert: it is the same
  for every TradingView user's webhooks;
- **the token in the URL**, which says which profile the alert is for, and
  is the one secret that keeps another TradingView user's alerts out.

Neither is enough alone, and both are checked before a body is read.

## The edge

The certificate is verified where TLS ends: at an edge in front of
QuantForge, which the operator runs. The listener itself speaks plain HTTP,
as `serve run` does, and is never reached from outside.

An edge does four things:

1. **It ends TLS on port 443** with the certificate of the address the
   alerts are sent to.
2. **It requires a client certificate and verifies it** against the
   authorities the operator trusts for TradingView, and no others: the
   chain, the signatures and the dates. TradingView's documentation names
   the issuer and the root
   ([futures-venues.md](futures-venues.md#tradingview-webhooks)), and a
   public authority that signs other customers' certificates is why the
   next step exists.
3. **It holds the certificate to TradingView's identity:** the subject's
   organization, `TradingView, Inc.`. TradingView's documentation says to
   rely on that attribute, since the certificate's common name, its
   alternative name, its issuer and its chain may change when it is
   renewed.
4. **It forwards the verified certificate's subject in one header, which
   it sets itself.** Whatever a sender wrote in that header's place is
   removed, so nothing a sender writes reaches the listener as the edge's
   word.

### TradingView's certificate is issued for email

TradingView's documentation gives its certificate one extended key usage,
**email protection**, under an S/MIME authority. A TLS library refuses such
a certificate for client authentication unless it is told otherwise:
OpenSSL answers `unsuitable certificate purpose` (error 26), which nginx
and HAProxy pass on, and Go's and rustls' verifiers refuse it with no
setting to change. An edge has to verify the chain and pass over that one
error, and nothing else. The reference edge does, and a test holds it to
it ([what was exercised](#what-was-exercised)). Whether TradingView's real
certificate is as its documentation describes was not tried here
([what TradingView leaves open](#what-tradingview-leaves-open)).

### The reference edge

[`deploy/edge/haproxy.cfg`](../deploy/edge/haproxy.cfg) is an edge for
HAProxy 2.2 or later. It reads four values from its environment: the
address it binds, the address's certificate with its key, the authorities
TradingView's certificate is trusted under, and the listener it forwards
to.

<!-- begin: edge configuration -->
```haproxy
# The TLS edge in front of QuantForge's webhook listener
# (docs/webhook-admission.md): HAProxy ends TLS on port 443, verifies the
# client certificate TradingView presents, and forwards a delivery to the
# listener with the verified certificate's subject in one header.
#
#   export QF_EDGE_BIND=:443                    # TradingView delivers to 443 alone, over IPv4
#   export QF_EDGE_CERT=/etc/haproxy/site.pem   # this address's certificate, with its key
#   export QF_EDGE_CLIENT_CA=/etc/haproxy/tradingview-ca.pem
#   export QF_EDGE_UPSTREAM=127.0.0.1:9601      # the webhook listener
#   haproxy -f deploy/edge/haproxy.cfg
#
# The hop to QF_EDGE_UPSTREAM is plain HTTP, and a delivery's path holds its
# profile's token. Keep the listener on this machine, or on a network that
# holds this edge and the listener and nothing else: anything wider needs a
# tunnel that encrypts the hop and lets no one else onto it.
#
# QF_EDGE_CLIENT_CA holds the authorities TradingView's certificate is
# trusted under: the root its documentation names, and the intermediate
# under it. Nothing else is trusted, a public authority least of all.

global
    log stdout format raw local0 info
    ssl-default-bind-options ssl-min-ver TLSv1.2

defaults
    mode http
    log global
    # No line names a URL: a delivery's path holds its profile's token.
    log-format "%ci [%tr] %ft %b %ST %B bytes %Ta ms verify=%[ssl_c_verify] organization=%{+Q}[ssl_c_s_dn(O)]"
    option dontlognull
    # A request's head arrives within half a second. Its body is not waited
    # for here: it goes on as it arrives, and the listener holds it to the
    # delivery's deadline, which it answers 503 at for TradingView to deliver
    # again. A body waited for here would be a 408, which TradingView does not.
    timeout http-request 500ms
    timeout client 5s
    timeout connect 1s
    # Past the listener's own deadline of 2 seconds, by which it answers 503
    # for TradingView to deliver again. An answer later than this one is 504
    # here, and TradingView has given up at 3 seconds either way.
    timeout server 2800ms

frontend tradingview
    # A client certificate is required, and verified against
    # QF_EDGE_CLIENT_CA alone: its chain, its signatures and its dates. One
    # error is passed over, on the certificate (crt) and on its authorities
    # (ca): 26, a purpose other than TLS client authentication. TradingView
    # presents a certificate issued for email protection, which OpenSSL
    # refuses for a client by default.
    bind "${QF_EDGE_BIND}" ssl crt "${QF_EDGE_CERT}" ca-file "${QF_EDGE_CLIENT_CA}" verify required crt-ignore-err 26 ca-ignore-err 26

    # Whatever the sender wrote in the header's place never goes on.
    http-request del-header X-Client-Cert-Subject

    # The certificate is TradingView's: the organization its documentation
    # says to rely on, whatever else changes when the certificate is renewed.
    http-request deny deny_status 403 unless { ssl_c_used } { ssl_c_s_dn(O) -m str "TradingView, Inc." }

    # Only deliveries go on: a POST under /hooks/, of a signal's size at most.
    http-request deny deny_status 404 unless { path -m beg /hooks/ }
    http-request deny deny_status 405 unless METH_POST
    http-request deny deny_status 413 if { req.hdr_val(content-length) gt 4096 }

    # TradingView's four addresses, for an edge that takes no one else's
    # connection. They are its documentation's, and can change.
    # http-request deny deny_status 403 unless { src 52.89.214.238 34.212.75.30 54.218.53.128 52.32.178.7 }

    # The verified certificate's subject, as the listener reads it (RFC 2253).
    http-request set-header X-Client-Cert-Subject %[ssl_c_s_dn(,0,rfc2253)]

    default_backend quantforge

backend quantforge
    # The trusted hop: the listener on this machine, or on a network that
    # holds the two and nothing else. Whoever reaches the listener can write
    # the header above.
    option httpchk GET /healthz
    http-check expect status 200
    # A listener that takes no connection is a 503 at once, which TradingView
    # delivers again: a connection tried again here would outlast the 3
    # seconds TradingView waits, and a delivery it gave up on is not resent.
    retries 0
    server webhook "${QF_EDGE_UPSTREAM}" check inter 2s
```
<!-- end: edge configuration -->

What it refuses, and how a sender sees it:

| What arrived | The edge |
| --- | --- |
| No client certificate | Ends the handshake |
| A certificate under an authority it does not trust, or signed by itself, whatever its subject | Ends the handshake |
| A certificate that ran out, or is not valid yet | Ends the handshake |
| A verified certificate of another organization | `403` |
| Anything but a `POST` under `/hooks/` that says it brings at most 4096 bytes | `405`, `404` or `413` |
| A request whose head has not arrived half a second after its connection | `408` |
| A verified certificate of `TradingView, Inc.` | Forwards it, with the subject in `X-Client-Cert-Subject` |

Its log names the sender's address, the status, the verification result and
the certificate's organization, and never the request line: the path holds
the token.

**An answer the edge makes itself is not the listener's.** Where the
listener takes no connection, HAProxy answers `503` at once (`retries 0`),
which TradingView sends again.
Where the listener does not answer within `timeout server`, HAProxy answers
`504`, which TradingView does not send again; by then TradingView has given
up on the request anyway, and sends a timed-out request no second time
either. So the listener answers `503` by its own deadline, well inside
both.

**The edge does not wait for a body.** It forwards a delivery once its head
has arrived, and the body goes on as it arrives, so the listener's deadline
covers it: a body still on its way then is the listener's `503`, which
TradingView sends again. Had the edge read the body itself, a slow one
would have been its `408`, which TradingView does not send again, and the
time it took would have come on top of the listener's budget. What the
edge does wait for is a request's head, half a second, and a head that
takes longer is a `408`. A body's size is held here to what its head says
of it, and at the listener to what arrives.

**The hop to the listener is plain HTTP.** A delivery's path holds its
profile's token, and the header holds the subject, so both cross that hop
as they are. On the machine that runs the edge and the listener, they
never leave it. On a network, it holds the two and nothing else; anything
wider needs a tunnel that encrypts the hop and lets no one else onto it.

### Another edge

A load balancer, or another proxy, is an edge if it does the same four
things. What the listener needs from it is one header holding the verified
certificate's subject as an RFC 4514 distinguished name, such as
`CN=TradingView Webhooks,O=TradingView\, Inc.,L=Westerville,ST=Ohio,C=US`,
set by the edge on every request it forwards and never passed through from
the sender, and sent only for a certificate whose chain it verified. Its
host tells the listener the header's name
([below](#what-the-listener-takes-from-its-edge)). An edge that forwards a
certificate without verifying it, or appends its header beside a sender's,
is not one.

## What the listener takes from its edge

The listener holds every delivery to its `server::EdgeRule` before
anything else, its URL included:

<!-- begin: edge rule -->
- the header: `x-client-cert-subject`
- the organization: `TradingView, Inc.`
<!-- end: edge rule -->

- **The header comes once.** A delivery without it did not come through the
  edge. A delivery with two came through something that added a header
  beside the sender's, and is refused like the first.
- **Its value is a distinguished name, read strictly.** The name is read by
  RFC 4514's rules, every escape undone, and nothing is guessed: a value in
  quotes, the slash-separated form of older tools, or two names joined into
  one field is no name.
- **The subject holds the organization exactly once, with exactly that
  text.** An organization written inside another attribute, a second
  organization, or one that differs by a letter's case is another sender.
  The other attributes are free to change, as TradingView says they may.

`EdgeRule::tradingview()` is that rule. `EdgeRule::new(header, subject)`
names another edge's header and the attributes a subject must hold, each
once: a load balancer forwards the subject under a name of its own.

A delivery that fails the rule is answered `403`, whatever token its URL
holds, so a caller that is not the edge learns nothing of the tokens.

**The header proves nothing by itself.** Whoever reaches the listener can
write it. The listener is bound where its edge alone reaches it: the
loopback address of the machine that runs both, or a network that holds the
two and nothing else. It is never bound to an address another machine can
reach, and no test of the listener's can show that it is not.

## The address and its token

A profile's alerts are sent to

```text
https://<the edge's address>/hooks/<token>
```

The **token** selects the profile (ADR 0002 §9, §15). It is an opaque
secret of the ingress, scoped to one profile: it opens that profile's
address and nothing else. It is no exchange credential, and no credential
of any kind belongs in a webhook's URL or body.

<!-- begin: token rule -->
- length: 32 to 128 characters
- alphabet: `A-Z`, `a-z`, `0-9`, `-` and `_`
<!-- end: token rule -->

That is what a URL's path carries as written, so a token is never encoded
and never compared in two spellings. 32 random bytes in URL-safe base64
without padding make one of 43 characters:

```bash
openssl rand -base64 32 | tr '+/' '-_' | tr -d '='
```

- **One token for each profile, and one profile for each token.**
  `WebhookRoutes` refuses a second token for a profile and a token given to
  two.
- **A token is never kept.** The routes hold each token's SHA-256, find a
  profile by the digest of what a delivery sent, and show only profile IDs.
- **The inbox records the profile, never the token.** Nothing of a token is
  written to a store, a log or an answer.
- **A URL of no profile is answered `404`,** with words that name no path:
  a mistyped URL holds most of a token.
- **A token is rotated by its host:** routes made with the new token stop
  the old URL at once. Where a profile keeps its token's reference is the
  profile commands' ([below](#what-this-leaves-to-later-stories)).

The payload's `profile` must name the profile its URL selected. A signal
for another profile is recorded, for the URL's profile, as refused
(`ambiguous_selection`), and reaches no other profile's inbox: a payload
asserts, and never selects ([signal-payload.md](signal-payload.md#what-a-payload-cannot-do)).

## What a delivery is held to

In this order, and each before the next is looked at:

| What | Held to | Otherwise |
| --- | --- | --- |
| The edge's word | [The rule above](#what-the-listener-takes-from-its-edge) | `403 forbidden` |
| The URL's token | A profile's, by `WebhookRoutes` | `404 not_found` |
| The profile's rate | `max_deliveries_per_min`: a minute's worth pass at once, then one more each time a minute's share has gone by | `429 rate_limited`, naming the limit and its value, with `Retry-After` |
| The body's size | A signal's 4096 bytes, arrived whole by the delivery's deadline | `400 invalid_request`; a body still on its way at the deadline, `503 unavailable` |
| The body | Signal version 1, strictly: every problem is named ([signal-payload.md](signal-payload.md#strict-by-design)) | `400 invalid_request` |
| The signal's profile, exchange and family | What the URL's profile is | Recorded as `rejected`, `ambiguous_selection` |
| An entry's age | The fire time no older than 60 seconds and no more than 5 seconds ahead, as the delivery arrives, by the one reading of the clock its record is then dated with; an exit never expires | Recorded as `rejected`, `stale` or `future_timestamp` |
| The signal's ID | One record for a profile and an ID, for good | `duplicate`, or `rejected` as a `conflict` where the payload differs |
| The instrument, and the policy an entry is admitted under | The venue's list and the profile's newest policy | Judged [after the answer](#after-the-answer) |

<!-- begin: webhook limits -->
- `budget`: 2 s
- `concurrency`: 8
- `max_deliveries_per_min`: 120
<!-- end: webhook limits -->

`server::WebhookLimits` holds the three, and a host may set each: a budget
of a minute at most, and at least one delivery at once and one a minute.
The rate is each profile's own. TradingView does not send a delivery again after a
`429`, so the rate is a bound on what a leaked token can cost, set well
above what a profile's alerts send: TradingView itself stops an alert that
fires more than 15 times in 3 minutes.

Nothing in a payload reaches the profile's settings, its account or its
credentials: the format has no field for them, and a member it does not
define refuses the body.

## The record before the answer

A delivery is answered `200` only after `SignalInbox::deliver` has
answered, and the inbox answers only with a record it can prove.

- **One durable commit.** `automation::InboxService` records the delivery
  in one unit of the execution store: the signal as `received`, or as
  `rejected` with its refusal and the event that tells of it, or, for a
  signal the inbox already holds, the note of one more delivery. Which of
  them it is the store decides in that write, so a refusal decided as a
  delivery arrives never judges a signal recorded before it: a resend that
  arrives too late is the duplicate it is. An `Ok`
  from the store is committed and flushed
  ([storage-durability.md](storage-durability.md#the-contract)).
- **Only on a store that keeps its commits.** `InboxService::open` reads
  the store's settings back and refuses a store that falls short of them,
  so no delivery is acknowledged on a weakened store. A host opens the
  store with durability enforced, as live trading does, which holds every
  later connection to the same.
- **No venue is asked.** What a signal needs a venue for is decided after
  the answer. A venue that is slow or down costs no delivery its answer.
- **Every wait ends by the delivery's deadline.** The deadline is the
  delivery's arrival plus `budget`. The wait for one of `concurrency`
  turns at the store ends at it. The inbox is handed it, and makes each
  store call through a store bounded by what is left of it
  (`AnyStore::within`): the wait for a connection, a SQLite lock, and
  PostgreSQL's lock and statement timeouts all fit inside what is left, and
  a call with nothing left is not made. The inbox makes at most three
  calls for a delivery, and repeats none.
- **The answer does not wait past it either.** A delivery whose record is
  not known 100 ms after its deadline is answered `503`, whatever its write
  is doing. A SQLite write that a failing disk holds cannot be interrupted
  ([storage-durability.md](storage-durability.md#how-long-a-call-may-take)),
  so this bound is the route's own.

With the default budget a delivery is answered within 2.1 seconds of its
head reaching the listener, its body's way there included. That leaves 0.9
seconds of TradingView's three for the connection, its TLS handshake, the
head's way to the edge and the answer's way back. An edge that is farther
from TradingView than that has its listener given a smaller budget.

**A delivery that was answered `503` may still have been recorded.** The
write can land after its deadline. Nothing is lost by that: TradingView
sends the delivery again, and the same delivery again is a duplicate.

## A commit whose answer was lost

A store can commit a write and lose the answer on its way back
(`outcome_unknown`, [storage-durability.md](storage-durability.md#when-a-call-fails)).
The inbox neither assumes the commit nor makes it again:

1. It reads the signal's record back, by the profile, the signal's ID and
   the hash of the payload the delivery brought.
2. **Found with that payload,** the signal is recorded, and the delivery
   is answered `200` as the `duplicate` it now is. What is proven is the
   signal's record: where it was an earlier delivery's, the note of this
   one may be missing from the inbox's list of deliveries.
3. **Not found, found with another payload, or not read before the
   deadline,** it is answered `503`. TradingView sends it again, and that
   delivery is the first, a duplicate or a conflict, as the inbox then
   holds it. The write may still land, so whoever follows the inbox looks
   for it for a minute ([after the answer](#after-the-answer)).

Admission sends nothing to an exchange, so nothing of an order is ever
repeated to mend an answer.

## The answers

| What arrived | Answer | TradingView then |
| --- | --- | --- |
| A delivery that was recorded | `200`, a [receipt](signal-payload.md#the-receipt) | Is done |
| A body that is not a signal | `400`, the protocol's error envelope with `invalid_request`, naming every problem | Does not send it again |
| A delivery its edge did not verify | `403 forbidden` | Does not send it again |
| A URL of no profile | `404 not_found` | Does not send it again |
| One delivery more than the profile's rate | `429 rate_limited`, with `Retry-After` | Does not send it again |
| A delivery that is not known to be recorded | `503 unavailable`, with `Retry-After` | Sends it again after 5 seconds, up to three times |
| A route whose profile the store does not hold | `500 internal` | Sends it again; the host's routes and its store disagree |

The listener never answers `504`: TradingView sends a `5xx` again, `504`
excepted. Every refusal is the protocol's error envelope, and says nothing
of a store's address or a token.

A receipt's state is what the delivery was to the inbox:

<!-- begin: receipt states -->
- `received`: the first delivery of its signal, recorded, and judged after
  the answer
- `rejected`: recorded and refused as it arrived, for the `refusal` it
  names: `ambiguous_selection`, `stale` or `future_timestamp`; or another
  payload under a recorded signal's ID, with `conflict`
- `duplicate`: a delivery already recorded, whatever its signal came to
  since; nothing is done twice
<!-- end: receipt states -->

`admitted` and `noop` are a signal's states [after its answer](#after-the-answer).
An inbox that judges before it answers may answer with them, and the route
writes their receipts.

## After the answer

A signal recorded as `received` is judged right after, by
`InboxService::judge`: resolved for its profile through the venue's list
and the profile's newest policy (`SignalService`), and admitted with its
intent, refused with its refusal, or found to ask for nothing, in place and
once (`ExecutionLedger::judge_received`).

- **Oldest first.** A pass reads the signals not judged yet in the order
  they were recorded, all of them.
- **By the time it arrived.** An entry's age is what it was when the
  delivery was recorded, so a venue that answered late delays an admission
  and never turns a timely entry stale. The executor holds an admitted
  entry to its age again just before it is sent (ADR 0002 §9).
- **A signal that cannot be judged waits, and so does every later one of
  its profile.** A venue that is down, or a store that cannot answer,
  leaves the signal `received`. Its profile's signals are never judged out
  of order, and the other profiles' go on, however many of the first one's
  wait before them, while a place among the profiles judged at once is
  free (next).
- **The profiles beside each other.** A pass judges one profile's signals
  one after another and the profiles at once, sixteen of them at a time
  (`PROFILES_AT_ONCE`), the next beginning as one ends. A venue that is
  slow to answer holds its profile's place until it answers or its wait is
  over, and holds up no other profile while a place is free. Once all
  sixteen are held by such venues, the next profile waits for one of them.
  What waits is read whole before any venue is asked, as far as 4,096
  signals (`READ_AHEAD`, which a host may lower), so a profile whose
  signals lie behind many of another's has its place too; past that many,
  a pass judges what it has read and reads on.
- **A venue is asked once for a profile in a pass,** and its list answers
  every signal of the profile in that pass, however often the pass reads
  the store. It is waited for 5 seconds (`VENUE_WAIT`); a venue that has
  not answered by then leaves the profile's signals waiting for the next
  pass. So a profile costs a pass that wait at most, however many of its
  signals wait. A pass is at least as long as its slowest profile, and
  longer where more than sixteen profiles wait on their venues: seventeen
  venues that each take the whole 5 seconds make a pass of about 10. A
  signal recorded while a pass is in progress is taken up by that pass
  where a later read of the store reaches it, and is then judged or left
  waiting as every signal is: behind an earlier one of its profile that
  waits, it waits too. Where no later read reaches it, it is the next
  pass's.
- **By whoever follows the inbox.** `InboxService::follow` runs a pass as
  its process starts, which takes up what an earlier process recorded and
  did not judge, one after each delivery recorded as `received`, and one a
  second after a pass that left a signal waiting. A pass blocks on the
  store between its requests to a venue, so it runs on a thread of its
  own, and never as a task beside the ones that answer deliveries.
- **Also where a write lands late.** After a commit that lost its answer,
  the follower goes on with a pass a second for a minute by the clock,
  whatever else wakes it meanwhile, so a write that lands after its
  delivery was refused is judged without waiting for the delivery to come
  again.
- **Until it is told to stop.** A follower told to stop leaves a pass in
  progress where it is: what that pass had not judged stays `received`,
  for the next process.

What the store holds decides the rest, as for every admission
([execution-store.md](execution-store.md#the-ledger-service)): an entry is
refused while an incident halts it or its position is held, and an exit is
admitted for the position its own profile entered before it fired.

## What is logged and counted

**No line holds a URL, a token or a body.** A line of a delivery names the
profile its URL selected, the signal's ID, the state it was answered with
and how long it took. A refusal's line says why, in the listener's words: a
body's problems name members a sender chose, so a body that is not a signal
is logged by its size alone. The reference edge's log format names no
request line for the same reason.

`Webhooks::counts` answers how many deliveries a listener answered, by what
each came to:

<!-- begin: delivery counts -->
- `recorded`: recorded for the first time, and not refused
- `rejected`: recorded for the first time, and refused
- `duplicate`: a delivery already recorded
- `conflict`: another payload under a recorded signal's ID
- `invalid`: a body that is not a signal
- `unverified`: a delivery its edge did not verify
- `unknown_route`: a URL of no profile
- `rate_limited`: one more than a profile's address takes in a minute
- `not_recorded`: not known to be recorded, and answered to be sent again
<!-- end: delivery counts -->

A delivery that is refused before the inbox is asked is counted and logged,
and leaves nothing in a store: it has no profile to be recorded for, or no
signal to be recorded as.

## Hosting it

No command starts the listener yet: the command that hosts the automation
does ([below](#what-this-leaves-to-later-stories)). What it has to do is
what the tests' receiver does:

```rust,ignore
// The store, opened with durability enforced, and bounded for each call.
let inbox = Arc::new(InboxService::open(
    move |left| store.within(left),
    Arc::new(SystemClock),
    limits.route_budget,
)?);
// Each profile's token, from wherever the host keeps its secrets.
let routes = WebhookRoutes::new().with(profile, &token)?;
inbox.check_routes(&routes)?;
let webhooks = Webhooks::new(inbox.clone(), routes, EdgeRule::tradingview(), WebhookLimits::default());
// The trusted hop: the loopback address, behind the edge.
let listener = TcpListener::bind("127.0.0.1:9601").await?;
// The judge blocks on the store: a thread of its own.
let runtime = tokio::runtime::Handle::current();
std::thread::spawn(move || runtime.block_on(inbox.follow(&venues, stopped)));
serve_webhooks(listener, webhooks, shutdown).await?;
```

`venues` gives the connector that lists a profile's venue, on the
profile's own product line and environment: a public read, so no
credential is needed to judge a signal
([automation-policy.md](automation-policy.md#the-way-to-an-account)).

## SQLite and PostgreSQL

The route, the service and every rule above are the same code on both
backends: a delivery is recorded through the `ExecutionStore` and
`PolicyStore` ports, and a store is bounded by `within` whichever it is.
What differs is what a wait is made of
([storage-durability.md](storage-durability.md#how-long-a-call-may-take)):

| Wait | SQLite | PostgreSQL |
| --- | --- | --- |
| A turn at the store | The route's `concurrency` | The same |
| A connection | None: one for each call | What is left of the deadline |
| A lock | Three quarters of what is left, by the clock | Three quarters of what is left, as `lock_timeout` |
| A statement | Not bounded by the store; the route stops waiting 100 ms past the deadline | Seven eighths of what is left, as `statement_timeout` |

`tests/webhook/` runs every scenario on both, on a store a process could
have started on, and the fixture's profiles are recorded with their venue,
account, environment and product family before any delivery is answered.

## What was exercised

`tests/webhook/` is the controlled receiver, with the route's own tests in
`src/server/webhook/`:

| What | How | Where |
| --- | --- | --- |
| The six alert templates, with an operator's two constants changed, rendered as TradingView renders them | Delivered through the route, recorded, then judged: four entries admitted with their intents, two exits with nothing to close | `deliveries`, both backends |
| The fixture's eleven delivery cases: a resend, a resend with a later fire time, another price, scale or stop under one ID, spacing and member order | Each step answered as the fixture says, one record for each signal, every delivery noted | `deliveries`, both backends |
| One alert to two profiles, and an inverse alert beside them | Two signals, each recorded with its own profile's venue, account, environment and family; each intent and each event its own profile's | `deliveries`, both backends |
| An alert at another profile's address | Recorded there as refused, and in no other inbox | `deliveries`, both backends |
| An entry too old or too early, an exit at any age, and a resend that arrives late | Refused as it arrives; the resend is still a duplicate, and is judged by when it first arrived | `deliveries`, both backends |
| A delivery refused as it arrives, of a signal the inbox holds unjudged | The duplicate it is: the held signal is not judged by it, and is admitted later as timely | `tests/execution/`, both backends |
| A delivery without the edge's header, with another subject, with the header twice, with other edges' headers | `403`, the inbox never asked | `src/server/webhook/` |
| A store that cannot be reached, for all four of TradingView's sends | `503` each time, nothing recorded; the next delivery is the first | `failures`, both backends |
| A commit that landed and lost its answer | Found by its identity and acknowledged as a duplicate; written once | `failures`, both backends |
| A lost answer whose commit did not land | `503`; the resend is recorded once | `failures`, both backends |
| A commit that landed, lost its answer, and could not be looked up in time | `503`, and the signal judged all the same by whoever follows the inbox, with no other delivery to wake it | `failures`, both backends |
| A commit that lost its answer and landed a second and a half after its delivery was refused | Judged without a resend | `failures`, both backends |
| The same, with seventy of another profile's deliveries recorded and judged before it lands | Judged without a resend: the follower looks for it by the clock, whatever else woke it | `failures`, both backends |
| A writer that holds SQLite's lock past the budget | `503` within the budget; recorded when it comes again | `failures`, SQLite |
| More deliveries at once than turns at the store, and an inbox slower than the deadline | One recorded, the rest `503` within the deadline | `src/server/webhook/` |
| A body still on its way at the deadline, and limits no listener can keep | `503`, not the delivery's fault; the limits held to ones it can | `src/server/webhook/` |
| A store whose settings cannot keep a commit | No inbox opens over it | `failures`, both backends |
| A venue that is down | Its profile's signals wait in order, another profile's are judged, and the entry is admitted ten minutes later as timely | `judging`, both backends |
| A venue that takes a request and never answers, with seventy of its profile's signals recorded first | Another profile's signal, recorded after all of them, is admitted while the venue is waited for; the pass ends after the 5 seconds a venue is given; a follower told to stop meanwhile stops at once | `judging`, both backends |
| An entry exactly as old as it may be, on a clock that moves on between readings | Recorded at the time its age was measured at, and admitted by the judge | `judging`, both backends |
| More of one profile's signals waiting than a pass reads at a time | Another profile's signal, recorded after all of them, is judged in the same pass; once the venue answers, all of them are judged with one request to it | `judging`, both backends |
| One profile more than a pass judges at once, the first with a venue that takes 4.5 seconds | The last profile's signal is judged while the first is still waited for; each venue is asked once | `judging`, both backends |
| More of one profile's signals than a pass reads before it asks a venue, so the pass reads the store twice | All judged with one request to the venue | `judging`, both backends |
| A process that ends before it judged a signal | The next one judges it | `judging`, both backends |
| The reference edge, as shipped, in front of the route | Below | `edge`, with HAProxy |

**The edge** was run as `deploy/edge/haproxy.cfg` stands, with look-alike
certificates made for the run: a root, an intermediate and a leaf that
carry the subject and the one extended key usage TradingView's
documentation gives its own. Through it, a delivery with that certificate
was recorded; one with three forged subject headers was recorded as the
duplicate it was, the route seeing one header; a store that was down was a
`503`; a verified certificate of another organization was refused `403`;
no certificate, the same subject under an untrusted authority or signed by
itself, and a certificate that had run out each ended at the handshake; a
delivery whose body stopped halfway was answered `503` by the listener two
seconds on, through the edge; an edge whose listener took no connection
answered `503` within a second and a half; and the edge's log held no
path. Without the edge's `crt-ignore-err 26
ca-ignore-err 26` the look-alike certificate is refused as an unsupported
certificate, which is what the setting is for.

The edge test runs where `QUANTFORGE_TEST_HAPROXY` names an `haproxy` and
`openssl` is on the path, and is skipped elsewhere: no CI job sets it yet.

## What TradingView leaves open

None of this was tried against a real alert. The open points are items of
[futures-venues.md](futures-venues.md#unverified-items), owned by the
deployment story (ALG-754):

<!-- begin: unverified items -->
- 44: that the certificate TradingView presents is as its documentation
  describes: issued for email protection alone, under the named root
- 45: whether TradingView sends the intermediate with its certificate
- 46: what the certificate is after its renewal, due by 17 February 2027
<!-- end: unverified items -->

The contract holds whichever way each resolves. If the certificate carries
client authentication too, the edge's one waiver passes over nothing. If
TradingView sends no intermediate, the operator's file of authorities
holds it, as the reference edge's comment says. If a renewal changes the
issuer, the operator replaces that file; if it changes the organization,
TradingView's own guidance no longer holds, and `EdgeRule::new` names what
a subject must hold.

## Decisions

Marko decided these on 2027-01-02, for QUA-205:

1. **The certificate is verified at an edge the operator runs, and the
   reference edge is HAProxy.** The listener speaks plain HTTP on a trusted
   hop and requires the subject its edge forwards. QuantForge does not end
   TLS itself.
2. **The route is a library function, and no command starts it yet.** The
   command that hosts the automation does.
3. **The expected identity is the subject's organization, `TradingView,
   Inc.`,** as TradingView's documentation says, and not the common name
   ADR 0002 §15 gives: that name is the certificate's alternative name
   today, and no subject's. The ADR stands as written; this page and
   [futures-venues.md](futures-venues.md#tradingview-webhooks) hold the
   later fact.
4. **A delivery is answered after its record, and judged after its
   answer.** No venue is asked on the request path.

## What this leaves to later stories

- **The command.** Starting the listener and the judge beside the executor,
  with a store opened with durability enforced, and stopping them, is the
  automation's lifecycle (ALG-752). Until then nothing listens.
- **Where a profile keeps its token.** A host hands the route each
  profile's token; the reference it is kept under, and rotating it, are the
  profile commands' (ALG-750). So is a profile's own age limit: every
  profile runs at the default of 60 seconds.
- **Routing.** Which venue a profile's signals are judged against is its
  host's to hand in (`SignalVenues`); building that from a store's profiles
  is ALG-767's.
- **Arming.** A signal for a profile that is not armed is refused there
  (ALG-750); admission records it first.
- **The executor.** Sizing an admitted entry, sending it and protecting it
  (ALG-745, ALG-746).
- **Deployment and a real alert.** The edge with a real certificate, the
  address's own certificate and its renewal, the listener and the edge as
  services, the latency of an acknowledgement measured against the
  3 seconds, and the open points above are ALG-754's. The edge test joins
  CI there, or when its maintainer adds `haproxy` to a job.
- **Metrics.** The counts are read through `Webhooks::counts`; a scrape of
  them belongs with the command that hosts the listener.
