//! The refusals of Binance's two futures APIs, classified as the
//! exchange-neutral kinds callers branch on. Each line has an error page of
//! its own: most codes are on both with one meaning, some are on one alone,
//! and -4087, -4088 and -4202 mean something else on each. So a code is read
//! by its own line's page, and one that page does not list is
//! [`ExchangeErrorKind::Other`], which nothing takes for a refusal.
//!
//! What decides a kind is what the answer proves. A code whose text leaves
//! open whether the request was carried out is
//! [`ExchangeErrorKind::OutcomeUnknown`], and only an answer that says
//! nothing was done is [`ExchangeErrorKind::Unavailable`]. The futures APIs
//! do say so of three answers of status 503, where Spot's documentation says
//! it of none.

use reqwest::StatusCode;

use crate::ExchangeErrorKind::{self, *};

/// Codes under the kind they mean.
type Codes = &'static [(ExchangeErrorKind, &'static [i64])];

/// What both error pages list, with one meaning.
const SHARED: Codes = &[
    (OutcomeUnknown, &[-1000, -1006, -1007, -1010, -4083]),
    (Unavailable, &[-1001, -1008, -1016]),
    (
        Unauthorized,
        &[-1002, -1011, -1022, -1109, -2014, -2015, -4056, -4057],
    ),
    (RateLimited, &[-1003, -1015]),
    (ClockSkew, &[-1021]),
    (UnknownSymbol, &[-1121]),
    (UnknownOrder, &[-2013]),
    (InsufficientBalance, &[-2018, -2019, -2028, -4050, -4051]),
    (
        RuleViolation,
        &[
            -1111, -2027, -4001, -4002, -4003, -4004, -4005, -4006, -4007, -4013, -4014, -4016,
            -4023, -4024, -4029, -4030,
        ],
    ),
    (
        Rejected,
        &[
            -1004, -1005, -1020, -1112, -2010, -2011, -2016, -2020, -2021, -2022, -2023, -2024,
            -2025, -4022, -4027, -4033, -4045, -4046, -4047, -4048, -4049, -4052, -4053, -4054,
            -4059, -4061, -4067, -4068, -4084, -4142, -4189, -4192,
        ],
    ),
    (
        InvalidRequest,
        &[
            -1013, -1014, -1023, -1100, -1101, -1102, -1103, -1104, -1105, -1106, -1108, -1110,
            -1113, -1114, -1115, -1116, -1117, -1118, -1119, -1120, -1125, -1127, -1128, -1130,
            -1136, -2026, -4000, -4008, -4009, -4010, -4011, -4012, -4015, -4017, -4018, -4019,
            -4020, -4021, -4025, -4026, -4028, -4031, -4032, -4044, -4055, -4058, -4060, -4062,
            -4082, -4086, -4104, -4120, -4135, -4137, -4138, -4139,
        ],
    ),
];

/// What the USDⓈ-M error page lists, and COIN-M's does not or means
/// something else by.
const LINEAR: Codes = &[
    (OutcomeUnknown, &[-2012, -4078]),
    (Unauthorized, &[-1099, -2017]),
    (UnknownSymbol, &[-4144]),
    (RuleViolation, &[-4164, -4183, -4184, -4210, -4211, -5029]),
    (
        Rejected,
        &[
            -1122, -4072, -4073, -4074, -4075, -4076, -4077, -4080, -4081, -4087, -4088, -4105,
            -4106, -4107, -4109, -4115, -4116, -4117, -4118, -4131, -4140, -4141, -4161, -4167,
            -4168, -4169, -4170, -4171, -4172, -4202, -4203, -4205, -4206, -4208, -4209, -4400,
            -4401, -4402, -4403, -4425, -5021, -5022, -5024, -5025, -5026, -5027, -5028, -5041,
            -5043, -5047,
        ],
    ),
    (
        InvalidRequest,
        &[
            -1126, -4063, -4064, -4065, -4066, -4069, -4070, -4071, -4079, -4085, -4114, -4165,
            -5037, -5038, -5039, -5040,
        ],
    ),
];

/// What the COIN-M error page lists, and USDⓈ-M's does not or means
/// something else by.
const INVERSE: Codes = &[
    (UnknownSymbol, &[-4087]),
    (RuleViolation, &[-4151, -4152, -4154, -4155, -4178]),
    (
        Rejected,
        &[
            -4089, -4090, -4111, -4112, -4113, -4150, -4188, -4194, -4195, -4196, -4197, -4198,
            -4199, -4200, -4201, -4202, -4220,
        ],
    ),
    (InvalidRequest, &[-4088, -4110]),
];

/// The kind of a USDⓈ-M refusal of `status`: `code` and `message` are
/// Binance's error body when it sent one, and `message` is the raw body
/// otherwise.
pub(super) fn classify_linear(
    status: StatusCode,
    code: Option<i64>,
    message: &str,
) -> ExchangeErrorKind {
    classify([SHARED, LINEAR], status, code, message)
}

/// The kind of a COIN-M refusal, as [`classify_linear`] reads one.
pub(super) fn classify_inverse(
    status: StatusCode,
    code: Option<i64>,
    message: &str,
) -> ExchangeErrorKind {
    classify([SHARED, INVERSE], status, code, message)
}

/// The status decides first where it says more than the body: a rate limit,
/// a backend that did not answer in time, and a server error, which leaves
/// the outcome unknown but for the three that say nothing was done. Then the
/// code decides, on a 4xx, Binance's refusal, alone.
fn classify(
    tables: [Codes; 2],
    status: StatusCode,
    code: Option<i64>,
    message: &str,
) -> ExchangeErrorKind {
    match status.as_u16() {
        429 | 418 => return RateLimited,
        // Binance's own servers waited in vain for the one behind them.
        408 => return OutcomeUnknown,
        503 if code.is_some_and(|code| says_nothing_was_done(code, message)) => {
            return Unavailable;
        }
        500..=599 => return OutcomeUnknown,
        _ => {}
    }
    match code.and_then(|code| known(tables, code, message)) {
        Some(kind) if status.is_client_error() => kind,
        // A code proves what Binance did only where the status refuses.
        Some(_) => OutcomeUnknown,
        None => match status.as_u16() {
            401 => Unauthorized,
            // The web application firewall's answer to a client it throttles.
            403 => RateLimited,
            _ => Other,
        },
    }
}

/// Whether a 503 with Binance's own error body is one its documentation
/// calls a failure, and safe to send again: -1008, the throttle of a system
/// under load, and two messages it gives without a code. Its third, "Unknown
/// error, please check your request or try again later.", is the one whose
/// request may have been carried out.
fn says_nothing_was_done(code: i64, message: &str) -> bool {
    code == -1008
        || matches!(
            message,
            "Service Unavailable."
                | "Internal error; unable to process your request. Please try again."
        )
}

fn known(tables: [Codes; 2], code: i64, message: &str) -> Option<ExchangeErrorKind> {
    // One code for every refused cancel, one of them for want of the order.
    if code == -2011 && message.to_ascii_lowercase().contains("unknown order sent") {
        return Some(UnknownOrder);
    }
    tables
        .into_iter()
        .flatten()
        .find(|(_, codes)| codes.contains(&code))
        .map(|(kind, _)| *kind)
}
