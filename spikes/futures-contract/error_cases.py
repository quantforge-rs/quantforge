#!/usr/bin/env python3
"""An independent reading of the errors Binance's futures answer with: every
code of the USDⓈ-M and of the COIN-M error page, and the statuses whose
meaning their general-info pages state.

It writes the cases the Rust classifier is held to:

    python3 -I spikes/futures-contract/error_cases.py --write tests/fixtures/binance_futures_errors.json

The script shares no code with the Rust. Each row is a code as its page has
it, by name and by the first message the page gives, with the one kind of
`ExchangeErrorKind` that this reading of the text gives it. A message that
ends in an ellipsis is the beginning of a longer one.

What decides a kind is what the answer proves:

- `outcome_unknown`: the request may have been executed, or the page says
  nothing of whether it was. An order is looked up before anything else.
- `unavailable`: Binance states that it did not process the request.
- Any other kind is a refusal: nothing was executed.

The two pages give three codes different meanings, -4087, -4088 and -4202,
and each lists codes the other does not, so a code is read by its own line's
page alone. A code its page does not list is `other`, which nothing takes for
a refusal.

Standard library only. Run it with `python3 -I`, from the repository root.
"""

import argparse
import json
import sys

FIXTURE_FORMAT = 1

READ = "2026-12-27"

SOURCES = [
    {
        "line": "linear",
        "page": "https://developers.binance.com/docs/derivatives/usds-margined-futures/error-code",
        "modified": "2026-12-25",
    },
    {
        "line": "linear",
        "page": "https://developers.binance.com/docs/derivatives/usds-margined-futures/general-info",
        "modified": "2026-12-25",
    },
    {
        "line": "inverse",
        "page": "https://developers.binance.com/docs/derivatives/coin-margined-futures/error-code",
        "modified": "2026-12-25",
    },
    {
        "line": "inverse",
        "page": "https://developers.binance.com/docs/derivatives/coin-margined-futures/general-info",
        "modified": "2026-12-25",
    },
]

UNKNOWN = "outcome_unknown"
UNAVAILABLE = "unavailable"
RATE_LIMITED = "rate_limited"
CLOCK_SKEW = "clock_skew"
UNAUTHORIZED = "unauthorized"
UNKNOWN_SYMBOL = "unknown_symbol"
UNKNOWN_ORDER = "unknown_order"
INSUFFICIENT = "insufficient_balance"
RULE = "rule_violation"
REJECTED = "rejected"
INVALID = "invalid_request"
OTHER = "other"

KINDS = {
    UNKNOWN,
    UNAVAILABLE,
    RATE_LIMITED,
    CLOCK_SKEW,
    UNAUTHORIZED,
    UNKNOWN_SYMBOL,
    UNKNOWN_ORDER,
    INSUFFICIENT,
    RULE,
    REJECTED,
    INVALID,
}

# How many codes each page lists, counted on the page apart from the rows.
LISTED = {"linear": 207, "inverse": 155}

# The codes the two pages give different meanings.
DIFFERENT = {-4087, -4088, -4202}

# A page's own wording for the matching engine's receive window: the request
# reached it too late, whatever the clocks say, so reading the clock again
# would mend nothing. -5028 is USDⓈ-M's and -4188 COIN-M's.
LATE_AT_THE_ENGINE = {"linear": -5028, "inverse": -4188}

# Each page's codes: the code, its name, its first message and its kind.
LINEAR = [
    (-1000, "UNKNOWN", "An unknown error occured while processing the request.", UNKNOWN),
    (-1001, "DISCONNECTED", "Internal error; unable to process your request. Please try again.", UNAVAILABLE),
    (-1002, "UNAUTHORIZED", "You are not authorized to execute this request.", UNAUTHORIZED),
    (-1003, "TOO_MANY_REQUESTS", "Too many requests; current limit is %s requests per minute…", RATE_LIMITED),
    (-1004, "DUPLICATE_IP", "This IP is already on the white list", REJECTED),
    (-1005, "NO_SUCH_IP", "No such IP has been white listed", REJECTED),
    (-1006, "UNEXPECTED_RESP", "An unexpected response was received from the message bus. Execution status unknown.", UNKNOWN),
    (-1007, "TIMEOUT", "Timeout waiting for response from backend server. Send status unknown; execution status unknown.", UNKNOWN),
    (-1008, "Request Throttled", "Server is currently overloaded with other requests. Please try again in a few minutes.", UNAVAILABLE),
    (-1010, "ERROR_MSG_RECEIVED", "ERROR_MSG_RECEIVED.", UNKNOWN),
    (-1011, "NON_WHITE_LIST", "This IP cannot access this route.", UNAUTHORIZED),
    (-1013, "INVALID_MESSAGE", "INVALID_MESSAGE.", INVALID),
    (-1014, "UNKNOWN_ORDER_COMPOSITION", "Unsupported order combination.", INVALID),
    (-1015, "TOO_MANY_ORDERS", "Too many new orders.", RATE_LIMITED),
    (-1016, "SERVICE_SHUTTING_DOWN", "This service is no longer available.", UNAVAILABLE),
    (-1020, "UNSUPPORTED_OPERATION", "This operation is not supported.", REJECTED),
    (-1021, "INVALID_TIMESTAMP", "Timestamp for this request is outside of the recvWindow.", CLOCK_SKEW),
    (-1022, "INVALID_SIGNATURE", "Signature for this request is not valid.", UNAUTHORIZED),
    (-1023, "START_TIME_GREATER_THAN_END_TIME", "Start time is greater than end time.", INVALID),
    (-1099, "NOT_FOUND", "Not found, unauthenticated, or unauthorized.", UNAUTHORIZED),
    (-1100, "ILLEGAL_CHARS", "Illegal characters found in a parameter.", INVALID),
    (-1101, "TOO_MANY_PARAMETERS", "Too many parameters sent for this endpoint.", INVALID),
    (-1102, "MANDATORY_PARAM_EMPTY_OR_MALFORMED", "A mandatory parameter was not sent, was empty/null, or malformed.", INVALID),
    (-1103, "UNKNOWN_PARAM", "An unknown parameter was sent.", INVALID),
    (-1104, "UNREAD_PARAMETERS", "Not all sent parameters were read.", INVALID),
    (-1105, "PARAM_EMPTY", "A parameter was empty.", INVALID),
    (-1106, "PARAM_NOT_REQUIRED", "A parameter was sent when not required.", INVALID),
    (-1108, "BAD_ASSET", "Invalid asset.", INVALID),
    (-1109, "BAD_ACCOUNT", "Invalid account.", UNAUTHORIZED),
    (-1110, "BAD_INSTRUMENT_TYPE", "Invalid symbolType.", INVALID),
    (-1111, "BAD_PRECISION", "Precision is over the maximum defined for this asset.", RULE),
    (-1112, "NO_DEPTH", "No orders on book for symbol.", REJECTED),
    (-1113, "WITHDRAW_NOT_NEGATIVE", "Withdrawal amount must be negative.", INVALID),
    (-1114, "TIF_NOT_REQUIRED", "TimeInForce parameter sent when not required.", INVALID),
    (-1115, "INVALID_TIF", "Invalid timeInForce.", INVALID),
    (-1116, "INVALID_ORDER_TYPE", "Invalid orderType.", INVALID),
    (-1117, "INVALID_SIDE", "Invalid side.", INVALID),
    (-1118, "EMPTY_NEW_CL_ORD_ID", "New client order ID was empty.", INVALID),
    (-1119, "EMPTY_ORG_CL_ORD_ID", "Original client order ID was empty.", INVALID),
    (-1120, "BAD_INTERVAL", "Invalid interval.", INVALID),
    (-1121, "BAD_SYMBOL", "Invalid symbol.", UNKNOWN_SYMBOL),
    (-1122, "INVALID_SYMBOL_STATUS", "Invalid symbol status.", REJECTED),
    (-1125, "INVALID_LISTEN_KEY", "This listenKey does not exist. Please use `POST /fapi/v1/listenKey` to recreate `listenKey`", INVALID),
    (-1126, "ASSET_NOT_SUPPORTED", "This asset is not supported.", INVALID),
    (-1127, "MORE_THAN_XX_HOURS", "Lookup interval is too big.", INVALID),
    (-1128, "OPTIONAL_PARAMS_BAD_COMBO", "Combination of optional parameters invalid.", INVALID),
    (-1130, "INVALID_PARAMETER", "Invalid data sent for a parameter.", INVALID),
    (-1136, "INVALID_NEW_ORDER_RESP_TYPE", "Invalid newOrderRespType.", INVALID),
    (-2010, "NEW_ORDER_REJECTED", "NEW_ORDER_REJECTED", REJECTED),
    (-2011, "CANCEL_REJECTED", "CANCEL_REJECTED", REJECTED),
    (-2012, "CANCEL_ALL_FAIL", "Batch cancel failure.", UNKNOWN),
    (-2013, "NO_SUCH_ORDER", "Order does not exist.", UNKNOWN_ORDER),
    (-2014, "BAD_API_KEY_FMT", "API-key format invalid.", UNAUTHORIZED),
    (-2015, "REJECTED_MBX_KEY", "Invalid API-key, IP, or permissions for action.", UNAUTHORIZED),
    (-2016, "NO_TRADING_WINDOW", "No trading window could be found for the symbol. Try ticker/24hrs instead.", REJECTED),
    (-2017, "API_KEYS_LOCKED", "API Keys are locked on this account.", UNAUTHORIZED),
    (-2018, "BALANCE_NOT_SUFFICIENT", "Balance is insufficient.", INSUFFICIENT),
    (-2019, "MARGIN_NOT_SUFFICIEN", "Margin is insufficient.", INSUFFICIENT),
    (-2020, "UNABLE_TO_FILL", "Unable to fill.", REJECTED),
    (-2021, "ORDER_WOULD_IMMEDIATELY_TRIGGER", "Order would immediately trigger.", REJECTED),
    (-2022, "REDUCE_ONLY_REJECT", "ReduceOnly Order is rejected.", REJECTED),
    (-2023, "USER_IN_LIQUIDATION", "User in liquidation mode now.", REJECTED),
    (-2024, "POSITION_NOT_SUFFICIENT", "Position is not sufficient.", REJECTED),
    (-2025, "MAX_OPEN_ORDER_EXCEEDED", "Reach max open order limit.", REJECTED),
    (-2026, "REDUCE_ONLY_ORDER_TYPE_NOT_SUPPORTED", "This OrderType is not supported when reduceOnly.", INVALID),
    (-2027, "MAX_LEVERAGE_RATIO", "Exceeded the maximum allowable position at current leverage.", RULE),
    (-2028, "MIN_LEVERAGE_RATIO", "Leverage is smaller than permitted: insufficient margin balance.", INSUFFICIENT),
    (-4000, "INVALID_ORDER_STATUS", "Invalid order status.", INVALID),
    (-4001, "PRICE_LESS_THAN_ZERO", "Price less than 0.", RULE),
    (-4002, "PRICE_GREATER_THAN_MAX_PRICE", "Price greater than max price.", RULE),
    (-4003, "QTY_LESS_THAN_ZERO", "Quantity less than zero.", RULE),
    (-4004, "QTY_LESS_THAN_MIN_QTY", "Quantity less than min quantity.", RULE),
    (-4005, "QTY_GREATER_THAN_MAX_QTY", "Quantity greater than max quantity.", RULE),
    (-4006, "STOP_PRICE_LESS_THAN_ZERO", "Stop price less than zero.", RULE),
    (-4007, "STOP_PRICE_GREATER_THAN_MAX_PRICE", "Stop price greater than max price.", RULE),
    (-4008, "TICK_SIZE_LESS_THAN_ZERO", "Tick size less than zero.", INVALID),
    (-4009, "MAX_PRICE_LESS_THAN_MIN_PRICE", "Max price less than min price.", INVALID),
    (-4010, "MAX_QTY_LESS_THAN_MIN_QTY", "Max qty less than min qty.", INVALID),
    (-4011, "STEP_SIZE_LESS_THAN_ZERO", "Step size less than zero.", INVALID),
    (-4012, "MAX_NUM_ORDERS_LESS_THAN_ZERO", "Max mum orders less than zero.", INVALID),
    (-4013, "PRICE_LESS_THAN_MIN_PRICE", "Price less than min price.", RULE),
    (-4014, "PRICE_NOT_INCREASED_BY_TICK_SIZE", "Price not increased by tick size.", RULE),
    (-4015, "INVALID_CL_ORD_ID_LEN", "Client order id is not valid.", INVALID),
    (-4016, "PRICE_HIGHTER_THAN_MULTIPLIER_UP", "Price is higher than mark price multiplier cap.", RULE),
    (-4017, "MULTIPLIER_UP_LESS_THAN_ZERO", "Multiplier up less than zero.", INVALID),
    (-4018, "MULTIPLIER_DOWN_LESS_THAN_ZERO", "Multiplier down less than zero.", INVALID),
    (-4019, "COMPOSITE_SCALE_OVERFLOW", "Composite scale too large.", INVALID),
    (-4020, "TARGET_STRATEGY_INVALID", "Target strategy invalid for orderType '%s',reduceOnly '%b'.", INVALID),
    (-4021, "INVALID_DEPTH_LIMIT", "Invalid depth limit.", INVALID),
    (-4022, "WRONG_MARKET_STATUS", "market status sent is not valid.", REJECTED),
    (-4023, "QTY_NOT_INCREASED_BY_STEP_SIZE", "Qty not increased by step size.", RULE),
    (-4024, "PRICE_LOWER_THAN_MULTIPLIER_DOWN", "Price is lower than mark price multiplier floor.", RULE),
    (-4025, "MULTIPLIER_DECIMAL_LESS_THAN_ZERO", "Multiplier decimal less than zero.", INVALID),
    (-4026, "COMMISSION_INVALID", "Commission invalid.", INVALID),
    (-4027, "INVALID_ACCOUNT_TYPE", "Invalid account type.", REJECTED),
    (-4028, "INVALID_LEVERAGE", "Invalid leverage", INVALID),
    (-4029, "INVALID_TICK_SIZE_PRECISION", "Tick size precision is invalid.", RULE),
    (-4030, "INVALID_STEP_SIZE_PRECISION", "Step size precision is invalid.", RULE),
    (-4031, "INVALID_WORKING_TYPE", "Invalid parameter working type", INVALID),
    (-4032, "EXCEED_MAX_CANCEL_ORDER_SIZE", "Exceed maximum cancel order size.", INVALID),
    (-4033, "INSURANCE_ACCOUNT_NOT_FOUND", "Insurance account not found.", REJECTED),
    (-4044, "INVALID_BALANCE_TYPE", "Balance Type is invalid.", INVALID),
    (-4045, "MAX_STOP_ORDER_EXCEEDED", "Reach max stop order limit.", REJECTED),
    (-4046, "NO_NEED_TO_CHANGE_MARGIN_TYPE", "No need to change margin type.", REJECTED),
    (-4047, "THERE_EXISTS_OPEN_ORDERS", "Margin type cannot be changed if there exists open orders.", REJECTED),
    (-4048, "THERE_EXISTS_QUANTITY", "Margin type cannot be changed if there exists position.", REJECTED),
    (-4049, "ADD_ISOLATED_MARGIN_REJECT", "Add margin only support for isolated position.", REJECTED),
    (-4050, "CROSS_BALANCE_INSUFFICIENT", "Cross balance insufficient.", INSUFFICIENT),
    (-4051, "ISOLATED_BALANCE_INSUFFICIENT", "Isolated balance insufficient.", INSUFFICIENT),
    (-4052, "NO_NEED_TO_CHANGE_AUTO_ADD_MARGIN", "No need to change auto add margin.", REJECTED),
    (-4053, "AUTO_ADD_CROSSED_MARGIN_REJECT", "Auto add margin only support for isolated position.", REJECTED),
    (-4054, "ADD_ISOLATED_MARGIN_NO_POSITION_REJECT", "Cannot add position margin: position is 0.", REJECTED),
    (-4055, "AMOUNT_MUST_BE_POSITIVE", "Amount must be positive.", INVALID),
    (-4056, "INVALID_API_KEY_TYPE", "Invalid api key type.", UNAUTHORIZED),
    (-4057, "INVALID_RSA_PUBLIC_KEY", "Invalid api public key", UNAUTHORIZED),
    (-4058, "MAX_PRICE_TOO_LARGE", "maxPrice and priceDecimal too large,please check.", INVALID),
    (-4059, "NO_NEED_TO_CHANGE_POSITION_SIDE", "No need to change position side.", REJECTED),
    (-4060, "INVALID_POSITION_SIDE", "Invalid position side.", INVALID),
    (-4061, "POSITION_SIDE_NOT_MATCH", "Order's position side does not match user's setting.", REJECTED),
    (-4062, "REDUCE_ONLY_CONFLICT", "Invalid or improper reduceOnly value.", INVALID),
    (-4063, "INVALID_OPTIONS_REQUEST_TYPE", "Invalid options request type", INVALID),
    (-4064, "INVALID_OPTIONS_TIME_FRAME", "Invalid options time frame", INVALID),
    (-4065, "INVALID_OPTIONS_AMOUNT", "Invalid options amount", INVALID),
    (-4066, "INVALID_OPTIONS_EVENT_TYPE", "Invalid options event type", INVALID),
    (-4067, "POSITION_SIDE_CHANGE_EXISTS_OPEN_ORDERS", "Position side cannot be changed if there exists open orders.", REJECTED),
    (-4068, "POSITION_SIDE_CHANGE_EXISTS_QUANTITY", "Position side cannot be changed if there exists position.", REJECTED),
    (-4069, "INVALID_OPTIONS_PREMIUM_FEE", "Invalid options premium fee", INVALID),
    (-4070, "INVALID_CL_OPTIONS_ID_LEN", "Client options id is not valid.", INVALID),
    (-4071, "INVALID_OPTIONS_DIRECTION", "Invalid options direction", INVALID),
    (-4072, "OPTIONS_PREMIUM_NOT_UPDATE", "premium fee is not updated, reject order", REJECTED),
    (-4073, "OPTIONS_PREMIUM_INPUT_LESS_THAN_ZERO", "input premium fee is less than 0, reject order", REJECTED),
    (-4074, "OPTIONS_AMOUNT_BIGGER_THAN_UPPER", "Order amount is bigger than upper boundary or less than 0, reject order", REJECTED),
    (-4075, "OPTIONS_PREMIUM_OUTPUT_ZERO", "output premium fee is less than 0, reject order", REJECTED),
    (-4076, "OPTIONS_PREMIUM_TOO_DIFF", "original fee is too much higher than last fee", REJECTED),
    (-4077, "OPTIONS_PREMIUM_REACH_LIMIT", "place order amount has reached to limit, reject order", REJECTED),
    (-4078, "OPTIONS_COMMON_ERROR", "options internal error", UNKNOWN),
    (-4079, "INVALID_OPTIONS_ID", "invalid options id", INVALID),
    (-4080, "OPTIONS_USER_NOT_FOUND", "user not found", REJECTED),
    (-4081, "OPTIONS_NOT_FOUND", "options not found", REJECTED),
    (-4082, "INVALID_BATCH_PLACE_ORDER_SIZE", "Invalid number of batch place orders.", INVALID),
    (-4083, "PLACE_BATCH_ORDERS_FAIL", "Fail to place batch orders.", UNKNOWN),
    (-4084, "UPCOMING_METHOD", "Method is not allowed currently. Upcoming soon.", REJECTED),
    (-4085, "INVALID_NOTIONAL_LIMIT_COEF", "Invalid notional limit coefficient", INVALID),
    (-4086, "INVALID_PRICE_SPREAD_THRESHOLD", "Invalid price spread threshold", INVALID),
    (-4087, "REDUCE_ONLY_ORDER_PERMISSION", "User can only place reduce only order", REJECTED),
    (-4088, "NO_PLACE_ORDER_PERMISSION", "User can not place order currently", REJECTED),
    (-4104, "INVALID_CONTRACT_TYPE", "Invalid contract type", INVALID),
    (-4105, "SYMBOL_REDUCE_ONLY", "Symbol is under position risk control, only reduce-only order is allowed.", REJECTED),
    (-4106, "SYMBOL_REDUCE_ONLY_BUY", "Symbol is under position risk control, buy order can only works with reduce-only.", REJECTED),
    (-4107, "SYMBOL_REDUCE_ONLY_SELL", "Symbol is under position risk control, sell order can only works with reduce-only.", REJECTED),
    (-4109, "INACTIVE_ACCOUNT", "Inactive account", REJECTED),
    (-4114, "INVALID_CLIENT_TRAN_ID_LEN", "clientTranId is not valid", INVALID),
    (-4115, "DUPLICATED_CLIENT_TRAN_ID", "clientTranId is duplicated", REJECTED),
    (-4116, "DUPLICATED_CLIENT_ORDER_ID", "clientOrderId is duplicated", REJECTED),
    (-4117, "STOP_ORDER_TRIGGERING", "stop order is triggering", REJECTED),
    (-4118, "REDUCE_ONLY_MARGIN_CHECK_FAILED", "ReduceOnly Order Failed. Please check your existing position and open orders", REJECTED),
    (-4120, "STOP_ORDER_SWITCH_ALGO", "Order type not supported for this endpoint. Please use the Algo Order API endpoints instead.", INVALID),
    (-4131, "MARKET_ORDER_REJECT", "The counterparty's best price does not meet the PERCENT_PRICE filter limit", REJECTED),
    (-4135, "INVALID_ACTIVATION_PRICE", "Invalid activation price", INVALID),
    (-4137, "QUANTITY_EXISTS_WITH_CLOSE_POSITION", "Quantity must be zero with closePosition equals true", INVALID),
    (-4138, "REDUCE_ONLY_MUST_BE_TRUE", "Reduce only must be true with closePosition equals true", INVALID),
    (-4139, "ORDER_TYPE_CANNOT_BE_MKT", "Order type can not be market if it's unable to cancel", INVALID),
    (-4140, "INVALID_OPENING_POSITION_STATUS", "Invalid symbol status for opening position", REJECTED),
    (-4141, "SYMBOL_ALREADY_CLOSED", "Symbol is closed", REJECTED),
    (-4142, "STRATEGY_INVALID_TRIGGER_PRICE", "REJECT: take profit or stop order will be triggered immediately", REJECTED),
    (-4144, "INVALID_PAIR", "Invalid pair", UNKNOWN_SYMBOL),
    (-4161, "ISOLATED_LEVERAGE_REJECT_WITH_POSITION", "Leverage reduction is not supported in Isolated Margin Mode with open positions", REJECTED),
    (-4164, "MIN_NOTIONAL", "Order's notional must be no smaller than 5.0 (unless you choose reduce only)", RULE),
    (-4165, "INVALID_TIME_INTERVAL", "Invalid time interval", INVALID),
    (-4167, "ISOLATED_REJECT_WITH_JOINT_MARGIN", "Unable to adjust to Multi-Assets mode with symbols of USDⓈ-M Futures under isolated-margin mode.", REJECTED),
    (-4168, "JOINT_MARGIN_REJECT_WITH_ISOLATED", "Unable to adjust to isolated-margin mode under the Multi-Assets mode.", REJECTED),
    (-4169, "JOINT_MARGIN_REJECT_WITH_MB", "Unable to adjust Multi-Assets Mode with insufficient margin balance in USDⓈ-M Futures.", REJECTED),
    (-4170, "JOINT_MARGIN_REJECT_WITH_OPEN_ORDER", "Unable to adjust Multi-Assets Mode with open orders in USDⓈ-M Futures.", REJECTED),
    (-4171, "NO_NEED_TO_CHANGE_JOINT_MARGIN", "Adjusted asset mode is currently set and does not need to be adjusted repeatedly.", REJECTED),
    (-4172, "JOINT_MARGIN_REJECT_WITH_NEGATIVE_BALANCE", "Unable to adjust Multi-Assets Mode with a negative wallet balance of margin available asset in USDⓈ-M Futures account.", REJECTED),
    (-4183, "ISOLATED_REJECT_WITH_JOINT_MARGIN", "Price is higher than stop price multiplier cap.", RULE),
    (-4184, "PRICE_LOWER_THAN_STOP_MULTIPLIER_DOWN", "Price is lower than stop price multiplier floor.", RULE),
    (-4189, "ACCOUNT_REDUCE_ONLY", "Restricted account permission: can only place reduceOnly order on the symbol.", REJECTED),
    (-4192, "COOLING_OFF_PERIOD", "Trade forbidden due to Cooling-off Period.", REJECTED),
    (-4202, "ADJUST_LEVERAGE_KYC_FAILED", "Intermediate Personal Verification is required for adjusting leverage over 20x", REJECTED),
    (-4203, "ADJUST_LEVERAGE_ONE_MONTH_FAILED", "More than 20x leverage is available one month after account registration.", REJECTED),
    (-4205, "ADJUST_LEVERAGE_X_DAYS_FAILED", "More than 20x leverage is available %s days after Futures account registration.", REJECTED),
    (-4206, "ADJUST_LEVERAGE_KYC_LIMIT", "Users in this country has limited adjust leverage.", REJECTED),
    (-4208, "ADJUST_LEVERAGE_ACCOUNT_SYMBOL_FAILED", "Current symbol leverage cannot exceed 20 when using position limit adjustment service.", REJECTED),
    (-4209, "ADJUST_LEVERAGE_SYMBOL_FAILED", "The max leverage of Symbol is 20x", REJECTED),
    (-4210, "STOP_PRICE_HIGHER_THAN_PRICE_MULTIPLIER_LIMIT", "Stop price is higher than price multiplier cap.", RULE),
    (-4211, "STOP_PRICE_LOWER_THAN_PRICE_MULTIPLIER_LIMIT", "Stop price is lower than price multiplier floor.", RULE),
    (-4400, "TRADING_QUANTITATIVE_RULE", "Futures Trading Quantitative Rules violated, only reduceOnly order is allowed, please try again later.", REJECTED),
    (-4401, "LARGE_POSITION_SYM_RULE", "Futures Trading Risk Control Rules of large position holding violated, only reduceOnly order is allowed…", REJECTED),
    (-4402, "COMPLIANCE_BLACK_SYMBOL_RESTRICTION", "Dear user, as per our Terms of Use and compliance with local regulations…", REJECTED),
    (-4403, "ADJUST_LEVERAGE_COMPLIANCE_FAILED", "Dear user, as per our Terms of Use and compliance with local regulations, the leverage can only up to 10x in your region", REJECTED),
    (-4425, "JOINT_MARGIN_REJECT_WITH_SIGNAL_LEAD", "Cannot switch to multi-asset mode due to active signal lead portfolio.", REJECTED),
    (-5021, "FOK_ORDER_REJECT", "Due to the order could not be filled immediately, the FOK order has been rejected.", REJECTED),
    (-5022, "GTX_ORDER_REJECT", "Due to the order could not be executed as maker, the Post Only order will be rejected.", REJECTED),
    (-5024, "MOVE_ORDER_NOT_ALLOWED_SYMBOL_REASON", "Symbol is not in trading status. Order amendment is not permitted.", REJECTED),
    (-5025, "LIMIT_ORDER_ONLY", "Only limit order is supported.", REJECTED),
    (-5026, "Exceed_Maximum_Modify_Order_Limit", "Exceed maximum modify order limit.", REJECTED),
    (-5027, "SAME_ORDER", "No need to modify the order.", REJECTED),
    (-5028, "ME_RECVWINDOW_REJECT", "Timestamp for this request is outside of the ME recvWindow.", REJECTED),
    (-5029, "MODIFICATION_MIN_NOTIONAL", "Order's notional must be no smaller than %s", RULE),
    (-5037, "INVALID_PRICE_MATCH", "Invalid price match", INVALID),
    (-5038, "UNSUPPORTED_ORDER_TYPE_PRICE_MATCH", "Price match only supports order type: LIMIT, STOP AND TAKE_PROFIT", INVALID),
    (-5039, "INVALID_SELF_TRADE_PREVENTION_MODE", "Invalid self trade prevention mode", INVALID),
    (-5040, "FUTURE_GOOD_TILL_DATE", "The goodTillDate timestamp must be greater than the current time plus 600 seconds…", INVALID),
    (-5041, "BBO_ORDER_REJECT", "No depth matches this BBO order", REJECTED),
    (-5043, "Existing_Pending_Modification", "A pending modification already exists for this order.", REJECTED),
    (-5047, "NOT_REDUCE_ONLY_ORDER", "The original order is not a reduce-only order.", REJECTED),
]

INVERSE = [
    (-1000, "UNKNOWN", "An unknown error occured while processing the request.", UNKNOWN),
    (-1001, "DISCONNECTED", "Internal error; unable to process your request. Please try again.", UNAVAILABLE),
    (-1002, "UNAUTHORIZED", "You are not authorized to execute this request.", UNAUTHORIZED),
    (-1003, "TOO_MANY_REQUESTS", "Too many requests; current limit is %s requests per minute…", RATE_LIMITED),
    (-1004, "DUPLICATE_IP", "This IP is already on the white list", REJECTED),
    (-1005, "NO_SUCH_IP", "No such IP has been white listed", REJECTED),
    (-1006, "UNEXPECTED_RESP", "An unexpected response was received from the message bus. Execution status unknown.", UNKNOWN),
    (-1007, "TIMEOUT", "Timeout waiting for response from backend server. Send status unknown; execution status unknown.", UNKNOWN),
    (-1008, "Request Throttled", "Server is currently overloaded with other requests. Please try again in a few minutes.", UNAVAILABLE),
    (-1010, "ERROR_MSG_RECEIVED", "ERROR_MSG_RECEIVED.", UNKNOWN),
    (-1011, "NON_WHITE_LIST", "This IP cannot access this route.", UNAUTHORIZED),
    (-1013, "INVALID_MESSAGE", "INVALID_MESSAGE.", INVALID),
    (-1014, "UNKNOWN_ORDER_COMPOSITION", "Unsupported order combination.", INVALID),
    (-1015, "TOO_MANY_ORDERS", "Too many new orders.", RATE_LIMITED),
    (-1016, "SERVICE_SHUTTING_DOWN", "This service is no longer available.", UNAVAILABLE),
    (-1020, "UNSUPPORTED_OPERATION", "This operation is not supported.", REJECTED),
    (-1021, "INVALID_TIMESTAMP", "Timestamp for this request is outside of the recvWindow.", CLOCK_SKEW),
    (-1022, "INVALID_SIGNATURE", "Signature for this request is not valid.", UNAUTHORIZED),
    (-1023, "START_TIME_GREATER_THAN_END_TIME", "Start time is greater than end time.", INVALID),
    (-1100, "ILLEGAL_CHARS", "Illegal characters found in a parameter.", INVALID),
    (-1101, "TOO_MANY_PARAMETERS", "Too many parameters sent for this endpoint.", INVALID),
    (-1102, "MANDATORY_PARAM_EMPTY_OR_MALFORMED", "A mandatory parameter was not sent, was empty/null, or malformed.", INVALID),
    (-1103, "UNKNOWN_PARAM", "An unknown parameter was sent.", INVALID),
    (-1104, "UNREAD_PARAMETERS", "Not all sent parameters were read.", INVALID),
    (-1105, "PARAM_EMPTY", "A parameter was empty.", INVALID),
    (-1106, "PARAM_NOT_REQUIRED", "A parameter was sent when not required.", INVALID),
    (-1108, "BAD_ASSET", "Invalid asset.", INVALID),
    (-1109, "BAD_ACCOUNT", "Invalid account.", UNAUTHORIZED),
    (-1110, "BAD_INSTRUMENT_TYPE", "Invalid symbolType.", INVALID),
    (-1111, "BAD_PRECISION", "Precision is over the maximum defined for this asset.", RULE),
    (-1112, "NO_DEPTH", "No orders on book for symbol.", REJECTED),
    (-1113, "WITHDRAW_NOT_NEGATIVE", "Withdrawal amount must be negative.", INVALID),
    (-1114, "TIF_NOT_REQUIRED", "TimeInForce parameter sent when not required.", INVALID),
    (-1115, "INVALID_TIF", "Invalid timeInForce.", INVALID),
    (-1116, "INVALID_ORDER_TYPE", "Invalid orderType.", INVALID),
    (-1117, "INVALID_SIDE", "Invalid side.", INVALID),
    (-1118, "EMPTY_NEW_CL_ORD_ID", "New client order ID was empty.", INVALID),
    (-1119, "EMPTY_ORG_CL_ORD_ID", "Original client order ID was empty.", INVALID),
    (-1120, "BAD_INTERVAL", "Invalid interval.", INVALID),
    (-1121, "BAD_SYMBOL", "Invalid symbol.", UNKNOWN_SYMBOL),
    (-1125, "INVALID_LISTEN_KEY", "This listenKey does not exist. Please use `POST /fapi/v1/listenKey` to recreate `listenKey`", INVALID),
    (-1127, "MORE_THAN_XX_HOURS", "Lookup interval is too big.", INVALID),
    (-1128, "OPTIONAL_PARAMS_BAD_COMBO", "Combination of optional parameters invalid.", INVALID),
    (-1130, "INVALID_PARAMETER", "Invalid data sent for a parameter.", INVALID),
    (-1136, "INVALID_NEW_ORDER_RESP_TYPE", "Invalid newOrderRespType.", INVALID),
    (-2010, "NEW_ORDER_REJECTED", "NEW_ORDER_REJECTED", REJECTED),
    (-2011, "CANCEL_REJECTED", "CANCEL_REJECTED", REJECTED),
    (-2013, "NO_SUCH_ORDER", "Order does not exist.", UNKNOWN_ORDER),
    (-2014, "BAD_API_KEY_FMT", "API-key format invalid.", UNAUTHORIZED),
    (-2015, "REJECTED_MBX_KEY", "Invalid API-key, IP, or permissions for action.", UNAUTHORIZED),
    (-2016, "NO_TRADING_WINDOW", "No trading window could be found for the symbol. Try ticker/24hrs instead.", REJECTED),
    (-2018, "BALANCE_NOT_SUFFICIENT", "Balance is insufficient.", INSUFFICIENT),
    (-2019, "MARGIN_NOT_SUFFICIEN", "Margin is insufficient.", INSUFFICIENT),
    (-2020, "UNABLE_TO_FILL", "Unable to fill.", REJECTED),
    (-2021, "ORDER_WOULD_IMMEDIATELY_TRIGGER", "Order would immediately trigger.", REJECTED),
    (-2022, "REDUCE_ONLY_REJECT", "ReduceOnly Order is rejected.", REJECTED),
    (-2023, "USER_IN_LIQUIDATION", "User in liquidation mode now.", REJECTED),
    (-2024, "POSITION_NOT_SUFFICIENT", "Position is not sufficient.", REJECTED),
    (-2025, "MAX_OPEN_ORDER_EXCEEDED", "Reach max open order limit.", REJECTED),
    (-2026, "REDUCE_ONLY_ORDER_TYPE_NOT_SUPPORTED", "This OrderType is not supported when reduceOnly.", INVALID),
    (-2027, "MAX_LEVERAGE_RATIO", "Exceeded the maximum allowable position at current leverage.", RULE),
    (-2028, "MIN_LEVERAGE_RATIO", "Leverage is smaller than permitted: insufficient margin balance.", INSUFFICIENT),
    (-4000, "INVALID_ORDER_STATUS", "Invalid order status.", INVALID),
    (-4001, "PRICE_LESS_THAN_ZERO", "Price less than 0.", RULE),
    (-4002, "PRICE_GREATER_THAN_MAX_PRICE", "Price greater than max price.", RULE),
    (-4003, "QTY_LESS_THAN_ZERO", "Quantity less than zero.", RULE),
    (-4004, "QTY_LESS_THAN_MIN_QTY", "Quantity less than min quantity.", RULE),
    (-4005, "QTY_GREATER_THAN_MAX_QTY", "Quantity greater than max quantity.", RULE),
    (-4006, "STOP_PRICE_LESS_THAN_ZERO", "Stop price less than zero.", RULE),
    (-4007, "STOP_PRICE_GREATER_THAN_MAX_PRICE", "Stop price greater than max price.", RULE),
    (-4008, "TICK_SIZE_LESS_THAN_ZERO", "Tick size less than zero.", INVALID),
    (-4009, "MAX_PRICE_LESS_THAN_MIN_PRICE", "Max price less than min price.", INVALID),
    (-4010, "MAX_QTY_LESS_THAN_MIN_QTY", "Max qty less than min qty.", INVALID),
    (-4011, "STEP_SIZE_LESS_THAN_ZERO", "Step size less than zero.", INVALID),
    (-4012, "MAX_NUM_ORDERS_LESS_THAN_ZERO", "Max mum orders less than zero.", INVALID),
    (-4013, "PRICE_LESS_THAN_MIN_PRICE", "Price less than min price.", RULE),
    (-4014, "PRICE_NOT_INCREASED_BY_TICK_SIZE", "Price not increased by tick size.", RULE),
    (-4015, "INVALID_CL_ORD_ID_LEN", "Client order id is not valid.", INVALID),
    (-4016, "PRICE_HIGHTER_THAN_MULTIPLIER_UP", "Price is higher than mark price multiplier cap.", RULE),
    (-4017, "MULTIPLIER_UP_LESS_THAN_ZERO", "Multiplier up less than zero.", INVALID),
    (-4018, "MULTIPLIER_DOWN_LESS_THAN_ZERO", "Multiplier down less than zero.", INVALID),
    (-4019, "COMPOSITE_SCALE_OVERFLOW", "Composite scale too large.", INVALID),
    (-4020, "TARGET_STRATEGY_INVALID", "Target strategy invalid for orderType '%s',reduceOnly '%b'.", INVALID),
    (-4021, "INVALID_DEPTH_LIMIT", "Invalid depth limit.", INVALID),
    (-4022, "WRONG_MARKET_STATUS", "market status sent is not valid.", REJECTED),
    (-4023, "QTY_NOT_INCREASED_BY_STEP_SIZE", "Qty not increased by step size.", RULE),
    (-4024, "PRICE_LOWER_THAN_MULTIPLIER_DOWN", "Price is lower than mark price multiplier floor.", RULE),
    (-4025, "MULTIPLIER_DECIMAL_LESS_THAN_ZERO", "Multiplier decimal less than zero.", INVALID),
    (-4026, "COMMISSION_INVALID", "Commission invalid.", INVALID),
    (-4027, "INVALID_ACCOUNT_TYPE", "Invalid account type.", REJECTED),
    (-4028, "INVALID_LEVERAGE", "Invalid leverage", INVALID),
    (-4029, "INVALID_TICK_SIZE_PRECISION", "Tick size precision is invalid.", RULE),
    (-4030, "INVALID_STEP_SIZE_PRECISION", "Step size precision is invalid.", RULE),
    (-4031, "INVALID_WORKING_TYPE", "Invalid parameter working type", INVALID),
    (-4032, "EXCEED_MAX_CANCEL_ORDER_SIZE", "Exceed maximum cancel order size.", INVALID),
    (-4033, "INSURANCE_ACCOUNT_NOT_FOUND", "Insurance account not found.", REJECTED),
    (-4044, "INVALID_BALANCE_TYPE", "Balance Type is invalid.", INVALID),
    (-4045, "MAX_STOP_ORDER_EXCEEDED", "Reach max stop order limit.", REJECTED),
    (-4046, "NO_NEED_TO_CHANGE_MARGIN_TYPE", "No need to change margin type.", REJECTED),
    (-4047, "THERE_EXISTS_OPEN_ORDERS", "Margin type cannot be changed if there exists open orders.", REJECTED),
    (-4048, "THERE_EXISTS_QUANTITY", "Margin type cannot be changed if there exists position.", REJECTED),
    (-4049, "ADD_ISOLATED_MARGIN_REJECT", "Add margin only support for isolated position.", REJECTED),
    (-4050, "CROSS_BALANCE_INSUFFICIENT", "Cross balance insufficient.", INSUFFICIENT),
    (-4051, "ISOLATED_BALANCE_INSUFFICIENT", "Isolated balance insufficient.", INSUFFICIENT),
    (-4052, "NO_NEED_TO_CHANGE_AUTO_ADD_MARGIN", "No need to change auto add margin.", REJECTED),
    (-4053, "AUTO_ADD_CROSSED_MARGIN_REJECT", "Auto add margin only support for isolated position.", REJECTED),
    (-4054, "ADD_ISOLATED_MARGIN_NO_POSITION_REJECT", "Cannot add position margin: position is 0.", REJECTED),
    (-4055, "AMOUNT_MUST_BE_POSITIVE", "Amount must be positive.", INVALID),
    (-4056, "INVALID_API_KEY_TYPE", "Invalid api key type.", UNAUTHORIZED),
    (-4057, "INVALID_RSA_PUBLIC_KEY", "Invalid api public key", UNAUTHORIZED),
    (-4058, "MAX_PRICE_TOO_LARGE", "maxPrice and priceDecimal too large,please check.", INVALID),
    (-4059, "NO_NEED_TO_CHANGE_POSITION_SIDE", "No need to change position side.", REJECTED),
    (-4060, "INVALID_POSITION_SIDE", "Invalid position side.", INVALID),
    (-4061, "POSITION_SIDE_NOT_MATCH", "Order's position side does not match user's setting.", REJECTED),
    (-4062, "REDUCE_ONLY_CONFLICT", "Invalid or improper reduceOnly value.", INVALID),
    (-4067, "POSITION_SIDE_CHANGE_EXISTS_OPEN_ORDERS", "Position side cannot be changed if there exists open orders.", REJECTED),
    (-4068, "POSITION_SIDE_CHANGE_EXISTS_QUANTITY", "Position side cannot be changed if there exists position.", REJECTED),
    (-4082, "INVALID_BATCH_PLACE_ORDER_SIZE", "Invalid number of batch place orders.", INVALID),
    (-4083, "PLACE_BATCH_ORDERS_FAIL", "Fail to place batch orders.", UNKNOWN),
    (-4084, "UPCOMING_METHOD", "Method is not allowed currently. Upcoming soon.", REJECTED),
    (-4086, "INVALID_PRICE_SPREAD_THRESHOLD", "Invalid price spread threshold.", INVALID),
    (-4087, "INVALID_PAIR", "Invalid pair.", UNKNOWN_SYMBOL),
    (-4088, "INVALID_TIME_INTERVAL", "Invalid time interval.", INVALID),
    (-4089, "REDUCE_ONLY_ORDER_PERMISSION", "User can only place reduce only order.", REJECTED),
    (-4090, "NO_PLACE_ORDER_PERMISSION", "User can not place order currently.", REJECTED),
    (-4104, "INVALID_CONTRACT_TYPE", "Invalid contract type.", INVALID),
    (-4110, "INVALID_CLIENT_TRAN_ID_LEN", "clientTranId is not valid.", INVALID),
    (-4111, "DUPLICATED_CLIENT_TRAN_ID", "clientTranId is duplicated.", REJECTED),
    (-4112, "REDUCE_ONLY_MARGIN_CHECK_FAILED", "ReduceOnly Order Failed. Please check your existing position and open orders.", REJECTED),
    (-4113, "MARKET_ORDER_REJECT", "The counterparty's best price does not meet the PERCENT_PRICE filter limit.", REJECTED),
    (-4120, "STOP_ORDER_SWITCH_ALGO", "Order type not supported for this endpoint. Please use the Algo Order API endpoints instead.", INVALID),
    (-4135, "INVALID_ACTIVATION_PRICE", "Invalid activation price.", INVALID),
    (-4137, "QUANTITY_EXISTS_WITH_CLOSE_POSITION", "Quantity must be zero with closePosition equals true.", INVALID),
    (-4138, "REDUCE_ONLY_MUST_BE_TRUE", "Reduce only must be true with closePosition equals true.", INVALID),
    (-4139, "ORDER_TYPE_CANNOT_BE_MKT", "Order type can not be market if it's unable to cancel.", INVALID),
    (-4142, "STRATEGY_INVALID_TRIGGER_PRICE", "REJECT: take profit or stop order will be triggered immediately.", REJECTED),
    (-4150, "ISOLATED_LEVERAGE_REJECT_WITH_POSITION", "Leverage reduction is not supported in Isolated Margin Mode with open positions.", REJECTED),
    (-4151, "PRICE_HIGHTER_THAN_STOP_MULTIPLIER_UP", "Price is higher than stop price multiplier cap.", RULE),
    (-4152, "PRICE_LOWER_THAN_STOP_MULTIPLIER_DOWN", "Price is lower than stop price multiplier floor.", RULE),
    (-4154, "STOP_PRICE_HIGHER_THAN_PRICE_MULTIPLIER_LIMIT", "Stop price is higher than price multiplier cap.", RULE),
    (-4155, "STOP_PRICE_LOWER_THAN_PRICE_MULTIPLIER_LIMIT", "PStop price is lower than price multiplier floor.", RULE),
    (-4178, "MIN_NOTIONAL", "Order's notional must be no smaller than one (unless you choose reduce only)", RULE),
    (-4188, "ME_INVALID_TIMESTAMP", "Timestamp for this request is outside of the ME recvWindow.", REJECTED),
    (-4189, "ACCOUNT_REDUCE_ONLY", "Restricted account permission: can only place reduceOnly order on the symbol.", REJECTED),
    (-4192, "COOLING_OFF_PERIOD", "Trade forbidden due to Cooling-off Period.", REJECTED),
    (-4194, "ADJUST_LEVERAGE_KYC_FAILED", "Intermediate Personal Verification is required for adjusting leverage over 20x.", REJECTED),
    (-4195, "ADJUST_LEVERAGE_ONE_MONTH_FAILED", "More than 20x leverage is available one month after account registration.", REJECTED),
    (-4196, "LIMIT_ORDER_ONLY", "Only limit order is supported.", REJECTED),
    (-4197, "SAME_ORDER", "No need to modify the order.", REJECTED),
    (-4198, "EXCEED_MAX_MODIFY_ORDER_LIMIT", "Exceed maximum modify order limit.", REJECTED),
    (-4199, "MOVE_ORDER_NOT_ALLOWED_SYMBOL_REASON", "Symbol is not in trading status. Order amendment is not permitted.", REJECTED),
    (-4200, "ADJUST_LEVERAGE_X_DAYS_FAILED", "More than 20x leverage is available 30 days after Futures account registration.", REJECTED),
    (-4201, "ADJUST_LEVERAGE_KYC_LIMIT", "Users in this country has limited adjust leverage.", REJECTED),
    (-4202, "ADJUST_LEVERAGE_ACCOUNT_SYMBOL_FAILED", "Current symbol leverage cannot exceed 20 when using position limit adjustment service.", REJECTED),
    (-4220, "CANNOT_CHANGE_DUAL_SIDE", "The operation is rejected because the CM dual-side is not allowed to be different from UM dual-side.", REJECTED),
]


def binance(code, message):
    """An error body as Binance writes one."""
    return json.dumps({"code": code, "msg": message}, ensure_ascii=False, separators=(",", ":"))


# Answers whose status or wording decides, the same on both lines: what the
# answer is, its status, its body and its kind.
ANSWERS = [
    (
        "a request over the weight limit",
        429,
        binance(-1003, "Too many requests; current limit is 2400 requests per minute."),
        RATE_LIMITED,
    ),
    (
        "an order over the account's limit",
        429,
        binance(-1015, "Too many new orders; current limit is 300 orders per 10 SECOND."),
        RATE_LIMITED,
    ),
    ("a rate limit whose body says nothing", 429, "", RATE_LIMITED),
    ("a rate limit that carries another code", 429, binance(-1121, "Invalid symbol."), RATE_LIMITED),
    (
        "a banned IP",
        418,
        binance(-1003, "Way too many requests; IP banned until 1800000200000."),
        RATE_LIMITED,
    ),
    ("the web application firewall's block", 403, "<html>403 Forbidden</html>", RATE_LIMITED),
    ("credentials refused without a code", 401, "", UNAUTHORIZED),
    ("a malformed key", 401, binance(-2014, "API-key format invalid."), UNAUTHORIZED),
    (
        "a refused timestamp on the status of refused credentials",
        401,
        binance(-1021, "Timestamp for this request is outside of the recvWindow."),
        CLOCK_SKEW,
    ),
    (
        "a cancel of an order that is no longer open",
        400,
        binance(-2011, "Unknown order sent."),
        UNKNOWN_ORDER,
    ),
    (
        "a cancel refused for another reason",
        400,
        binance(-2011, "CANCEL_REJECTED"),
        REJECTED,
    ),
    ("a code neither page lists", 400, binance(-9999, "A new error."), OTHER),
    ("the undocumented code of a path that does not exist", 404, binance(-5000, "Path /fapi/v9/time, Method GET is invalid"), OTHER),
    (
        "a timeout while Binance waited for its backend, whose outcome no page states",
        408,
        "",
        UNKNOWN,
    ),
    (
        "the same timeout under a code that refuses elsewhere",
        408,
        binance(-1021, "Timestamp for this request is outside of the recvWindow."),
        UNKNOWN,
    ),
    (
        "503, documented as an unknown execution status",
        503,
        binance(-1000, "Unknown error, please check your request or try again later."),
        UNKNOWN,
    ),
    (
        "503, documented as a failure to be sent again later",
        503,
        binance(0, "Service Unavailable."),
        UNAVAILABLE,
    ),
    (
        "503, documented as a failure that may be sent again",
        503,
        binance(-1001, "Internal error; unable to process your request. Please try again."),
        UNAVAILABLE,
    ),
    (
        "503, documented as throttled by system-level protection: a failure",
        503,
        binance(
            -1008,
            "Request throttled by system-level protection. Reduce-only/close-position orders are "
            "exempt. Please try again.",
        ),
        UNAVAILABLE,
    ),
    (
        "503 from something in between, which proves nothing",
        503,
        "<html><title>503 Service Unavailable</title></html>",
        UNKNOWN,
    ),
    ("503 as bare text, which is not Binance's error body", 503, "Service Unavailable.", UNKNOWN),
    (
        "503 under a code that refuses elsewhere",
        503,
        binance(-1021, "Timestamp for this request is outside of the recvWindow."),
        UNKNOWN,
    ),
    (
        "503 for a service shutting down, a code documented without a status",
        503,
        binance(-1016, "This service is no longer available."),
        UNKNOWN,
    ),
    (
        "a documented failure's wording on another server error",
        500,
        binance(0, "Service Unavailable."),
        UNKNOWN,
    ),
    ("throttling on another server error", 502, binance(-1008, "Please try again."), UNKNOWN),
    ("a gateway that timed out", 504, "", UNKNOWN),
    ("a redirect that carries a refusal", 307, binance(-2019, "Margin is insufficient."), UNKNOWN),
    ("a redirect that says nothing", 307, "", OTHER),
]


def check():
    """What must hold of the tables before a case is written."""
    lines = {"linear": LINEAR, "inverse": INVERSE}
    problems = []
    for line, rows in lines.items():
        codes = [row[0] for row in rows]
        if len(codes) != LISTED[line]:
            problems.append(f"{line}: {len(codes)} rows, but the page lists {LISTED[line]} codes")
        if len(set(codes)) != len(codes):
            problems.append(f"{line}: a code has two rows")
        if codes != sorted(codes, reverse=True):
            problems.append(f"{line}: the rows are out of order")
        problems += [f"{line}: {row[0]} has no kind" for row in rows if row[3] not in KINDS]
        late = next(row for row in rows if row[0] == LATE_AT_THE_ENGINE[line])
        if "ME recvWindow" not in late[2] or late[3] != REJECTED:
            problems.append(f"{line}: {late[0]} is the matching engine's refusal of a late request")
    linear = {row[0]: row for row in LINEAR}
    inverse = {row[0]: row for row in INVERSE}
    for code in sorted(linear.keys() & inverse.keys(), reverse=True):
        same_name = linear[code][1] == inverse[code][1]
        if same_name == (code in DIFFERENT):
            problems.append(f"{code}: the pages name it {linear[code][1]} and {inverse[code][1]}")
        if same_name and linear[code][3] != inverse[code][3]:
            problems.append(f"{code}: one name, {linear[code][1]}, and two kinds")
    problems += [f"{what}: {kind} is no kind" for what, _, _, kind in ANSWERS if kind not in KINDS | {OTHER}]
    if problems:
        sys.exit("no case was written:\n  " + "\n  ".join(problems))


def document():
    """The fixture's text: one row a line, so that a change reads as one."""

    def rows(items):
        return ",\n".join("      " + json.dumps(item, ensure_ascii=False) for item in items)

    answers = [
        {"what": what, "status": status, "body": body, "kind": kind}
        for what, status, body, kind in ANSWERS
    ]
    note = (
        "Binance's futures errors by line: code, name, first message and kind, each code read on a "
        "400; and, under answers, those whose status or wording decides on both lines. Regenerate "
        "with the script, never from the Rust code."
    )
    return "\n".join(
        [
            "{",
            f'  "format": {FIXTURE_FORMAT},',
            '  "written_by": "spikes/futures-contract/error_cases.py",',
            f'  "note": {json.dumps(note)},',
            f'  "read": "{READ}",',
            '  "sources": [',
            rows(SOURCES),
            "  ],",
            '  "codes": {',
            '    "linear": [',
            rows(LINEAR),
            "    ],",
            '    "inverse": [',
            rows(INVERSE),
            "    ]",
            "  },",
            '  "answers": [',
            rows(answers),
            "  ]",
            "}",
            "",
        ]
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--write", metavar="PATH", help="write the cases to PATH")
    arguments = parser.parse_args()
    check()
    text = document()
    json.loads(text)
    if arguments.write:
        with open(arguments.write, "w", encoding="utf-8", newline="\n") as out:
            out.write(text)
    print(f"{len(LINEAR)} USDⓈ-M codes, {len(INVERSE)} COIN-M codes and {len(ANSWERS)} answers", file=sys.stderr)


if __name__ == "__main__":
    main()
