//! SoFi Invest, the brokerage, mapped to the family brokerage profile: the
//! three DTOs schwab-cli defined and every brokerage CLI emits
//! (`brokerage-account-list/v1`, `position-list/v1`,
//! `brokerage-transaction-list/v1`), with splits and option events posted as
//! `RECEIVE_AND_DELIVER` rows the way cli-common's PROFILES.md ("Brokerage
//! rows for corporate actions") agrees.
//!
//! Everything here is pure: it reads SoFi's JSON and returns rows, so the
//! tests run on scrubbed fixtures. The HTTP side is `commands::invest`.
//!
//! # What SoFi serves (docs/api.md §3.7)
//!
//! - Accounts and holdings are typed JSON.
//! - The activity feed (`order-activity-page`) is **server-driven UI**: each
//!   row is display text (`"ABC $12 Put 1/15 sell"`, `"3 contracts at
//!   $1.20"`) and a list of labelled detail rows (`Quantity`, `Expiration
//!   date`, a fee tooltip). It names no position effect and no OCC symbol,
//!   so both are derived here: the symbol from the title and the expiration
//!   detail, the effect by replaying the account's whole history
//!   ([`assign_effects`]).

use std::collections::{BTreeMap, HashMap};

use pk_cli_core::Money;
use serde::Serialize;
use serde_json::Value;

// ------------------------------------------------------------------ numbers

/// A JSON number or numeric string as a plain decimal string, never in
/// exponent form (`1e-5` reads `0.00001`). `None` for anything else.
pub fn decimal_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => {
            let t = s.trim().replace(',', "");
            parse_micros(&t).map(|_| t)
        }
        Value::Number(n) => {
            let s = n.to_string();
            if s.contains(['e', 'E']) {
                let f = n.as_f64()?;
                let fixed = format!("{f:.8}");
                Some(trim_zeros(&fixed))
            } else {
                Some(s)
            }
        }
        _ => None,
    }
}

fn trim_zeros(s: &str) -> String {
    if !s.contains('.') {
        return s.to_string();
    }
    let t = s.trim_end_matches('0').trim_end_matches('.');
    if t.is_empty() || t == "-" {
        "0".into()
    } else {
        t.to_string()
    }
}

/// A decimal string in millionths (six places, the precision SoFi's
/// fractional shares stay within), so quantities compare and add exactly.
pub fn parse_micros(raw: &str) -> Option<i128> {
    let s = raw.trim().replace(',', "");
    let (neg, rest) = match s.strip_prefix('-') {
        Some(r) => (true, r.to_string()),
        None => (false, s.strip_prefix('+').unwrap_or(&s).to_string()),
    };
    let (whole, frac) = rest.split_once('.').unwrap_or((&rest, ""));
    if whole.is_empty() && frac.is_empty() {
        return None;
    }
    if !whole.bytes().all(|b| b.is_ascii_digit()) || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if frac.len() > 6 && frac[6..].bytes().any(|b| b != b'0') {
        return None;
    }
    let w: i128 = if whole.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    let f: i128 = format!("{:0<6}", &frac[..frac.len().min(6)]).parse().ok()?;
    let v = w.checked_mul(1_000_000)?.checked_add(f)?;
    Some(if neg { -v } else { v })
}

/// Millionths back to a decimal string, without trailing zeros.
pub fn micros_str(v: i128) -> String {
    let sign = if v < 0 { "-" } else { "" };
    let a = v.abs();
    trim_zeros(&format!("{sign}{}.{:06}", a / 1_000_000, a % 1_000_000))
}

/// A displayed dollar figure (`"$1,234.56"`, `"-$0.05"`) in cents.
pub fn cents_of_display(raw: &str) -> Option<i64> {
    let t = raw.trim();
    let neg = t.starts_with('-') || (t.starts_with('(') && t.ends_with(')'));
    let digits: String = t
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let m = parse_micros(&digits)?;
    if m % 10_000 != 0 {
        return None;
    }
    let c = i64::try_from(m / 10_000).ok()?;
    Some(if neg { -c } else { c })
}

/// A JSON number (SoFi's floats) as Money, to the cent.
pub fn money_num(v: &Value) -> Option<Money> {
    Money::parse_usd(&decimal_of(v)?)
}

/// `{ "amount": "<decimal>", "currencyCode": "USD" }` as Money.
fn money_obj(v: &Value) -> Option<Money> {
    let amount = v.get("amount").and_then(decimal_of)?;
    match v.get("currencyCode").and_then(Value::as_str) {
        None | Some("USD") => Money::parse_usd(&amount),
        Some(_) => None,
    }
}

fn s(v: &Value, key: &str) -> Option<String> {
    let t = v.get(key)?.as_str()?.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// The last four characters of an account number, the only part that is
/// ever output.
pub fn last4(n: &str) -> String {
    let chars: Vec<char> = n.chars().collect();
    chars[chars.len().saturating_sub(4)..].iter().collect()
}

// ------------------------------------------------------------------ dates

const MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

/// `"March 3, 2030"` or `"MARCH 3, 2030"` as ISO `2030-03-03`.
pub fn iso_from_long_date(raw: &str) -> Option<String> {
    let t = raw.trim().replace(',', "");
    let mut parts = t.split_whitespace();
    let month = parts.next()?.to_ascii_lowercase();
    let day: u32 = parts.next()?.parse().ok()?;
    let year: u32 = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    let m = MONTHS.iter().position(|n| *n == month)? + 1;
    if !(1..=31).contains(&day) || !(1900..=2200).contains(&year) {
        return None;
    }
    Some(format!("{year:04}-{m:02}-{day:02}"))
}

/// The leading `YYYY-MM-DD` of an ISO date or timestamp.
fn iso_day(raw: &str) -> Option<String> {
    let d = raw.get(..10)?;
    let b = d.as_bytes();
    (b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && d.bytes()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit()))
    .then(|| d.to_string())
}

// ------------------------------------------------------------------ options

/// An option contract, as the family names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contract {
    pub root: String,
    /// ISO expiration date.
    pub expires: String,
    /// `CALL` or `PUT`.
    pub put_call: &'static str,
    /// The strike as a decimal string (`"12"`, `"2.5"`).
    pub strike: String,
}

impl Contract {
    /// The OCC symbol: the root padded to six, `YYMMDD`, `C`/`P`, and the
    /// strike in thousandths over eight digits (`ABC   310117P00012000`).
    pub fn occ(&self) -> Option<String> {
        let strike = parse_micros(&self.strike)?;
        if strike < 0 || strike % 1_000 != 0 {
            return None;
        }
        let thousandths = strike / 1_000;
        if thousandths > 99_999_999 || self.root.is_empty() || self.root.len() > 6 {
            return None;
        }
        let ymd = self.expires.replace('-', "");
        if ymd.len() != 8 {
            return None;
        }
        Some(format!(
            "{:<6}{}{}{:08}",
            self.root,
            &ymd[2..],
            &self.put_call[..1],
            thousandths
        ))
    }
}

/// A holding's own option symbol, `ROOT YYYYMMDD[C|P] STRIKE` with spaces
/// between (`"ABC   20310117P   15.000"`, `"XYZ1  20300621C    1.000"`).
pub fn contract_from_holding_symbol(sym: &str) -> Option<Contract> {
    let mut parts = sym.split_whitespace();
    let root = parts.next()?.to_string();
    let dated = parts.next()?;
    let strike = parts.next()?;
    if parts.next().is_some() || dated.len() != 9 {
        return None;
    }
    let (ymd, cp) = dated.split_at(8);
    if !ymd.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let put_call = match cp {
        "C" => "CALL",
        "P" => "PUT",
        _ => return None,
    };
    parse_micros(strike)?;
    Some(Contract {
        root,
        expires: format!("{}-{}-{}", &ymd[..4], &ymd[4..6], &ymd[6..]),
        put_call,
        strike: trim_zeros(strike),
    })
}

/// The contract an activity title names: `"ABC $12 Put 1/15"` (the part
/// before any side or event word), its year from the `Expiration date`
/// detail when the row has one, else from the title's `M/D/YY`, else the
/// row's own year (an expiry or assignment row is dated in its month).
fn contract_from_title(
    root: &str,
    strike: &str,
    pc: &str,
    md: &str,
    expiration: Option<&str>,
    row_date: Option<&str>,
) -> Option<Contract> {
    let put_call = match pc {
        "Put" => "PUT",
        "Call" => "CALL",
        _ => return None,
    };
    let strike = strike.trim_start_matches('$').replace(',', "");
    parse_micros(&strike)?;
    let expires = match expiration.and_then(iso_from_long_date) {
        Some(d) => d,
        None => {
            let mut it = md.split('/');
            let m: u32 = it.next()?.parse().ok()?;
            let d: u32 = it.next()?.parse().ok()?;
            let y: u32 = match it.next() {
                Some(yy) => 2000 + yy.parse::<u32>().ok()?,
                None => row_date?.get(..4)?.parse().ok()?,
            };
            if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
                return None;
            }
            format!("{y:04}-{m:02}-{d:02}")
        }
    };
    Some(Contract {
        root: root.to_string(),
        expires,
        put_call,
        strike: trim_zeros(&strike),
    })
}

/// A title split as `<ROOT> $<strike> <Put|Call> <M/D[/YY]> [rest]`.
fn split_option_title(title: &str) -> Option<(&str, &str, &str, &str, &str)> {
    let mut it = title.splitn(5, ' ');
    let root = it.next()?;
    let strike = it.next()?;
    let pc = it.next()?;
    let md = it.next()?;
    let rest = it.next().unwrap_or("");
    (strike.starts_with('$') && matches!(pc, "Put" | "Call") && md.contains('/'))
        .then_some((root, strike, pc, md, rest))
}

// ------------------------------------------------------------------ accounts

/// One `brokerage-account-list/v1` row.
#[derive(Debug, Clone, Serialize)]
pub struct Account {
    /// SoFi's numeric account id: how its API addresses the account.
    pub id: String,
    /// The last four of the clearing account number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_number: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `MARGIN` when the account has a margin agreement, else `CASH`.
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// SoFi's registration (`INDIVIDUAL`, `JOINT`, `ROTH_IRA`, …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registration: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_retirement: Option<bool>,
    /// SoFi's product (`BROKERAGE`, …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opened: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub equity: Option<Money>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cash: Option<Money>,
}

/// The accounts read (`/wealth/backend/api/v1/user/accounts`), one row each.
pub fn accounts(v: &Value) -> Vec<Account> {
    v.as_array()
        .map(|rows| rows.iter().filter_map(account).collect())
        .unwrap_or_default()
}

fn account(r: &Value) -> Option<Account> {
    let id = match r.get("accountId")? {
        Value::Number(n) => n.to_string(),
        Value::String(t) if !t.is_empty() => t.clone(),
        _ => return None,
    };
    let ty = r.get("type");
    let retirement = r
        .get("retirementAccount")
        .and_then(Value::as_bool)
        .or_else(|| ty?.get("retirementAccountType")?.as_bool());
    Some(Account {
        id,
        account_number: s(r, "apexAccountNumber").map(|n| last4(&n)),
        name: s(r, "nickname"),
        description: ty.and_then(|t| s(t, "description")),
        kind: r
            .get("marginAgreement")
            .and_then(Value::as_bool)
            .map(|m| if m { "MARGIN" } else { "CASH" }.to_string()),
        registration: ty.and_then(|t| s(t, "type")),
        is_retirement: retirement,
        product: s(r, "productSubtype"),
        status: r.get("status").and_then(|st| s(st, "statusCode")),
        open: r.get("open").and_then(Value::as_bool),
        opened: s(r, "openDate").and_then(|d| iso_day(&d)),
        equity: r.get("totalEquityValue").and_then(money_num),
        cash: None,
    })
}

/// The account's cash, from the buying-power read
/// (`/wealth/backend/api/v2/buying-power`): `totalCashAmount`.
pub fn cash_of(buying_power: &Value) -> Option<Money> {
    buying_power.get("totalCashAmount").and_then(money_num)
}

/// The fields every position and transaction row repeats from its account,
/// so a consumer reads each row's tax status without a join.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Stamp {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_number: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registration: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_retirement: Option<bool>,
}

impl Stamp {
    pub fn of(a: &Account) -> Self {
        Stamp {
            account_id: Some(a.id.clone()),
            account_number: a.account_number.clone(),
            account_type: a.kind.clone(),
            registration: a.registration.clone(),
            is_retirement: a.is_retirement,
        }
    }
}

// ------------------------------------------------------------------ positions

/// One open tax lot of a position.
#[derive(Debug, Clone, Serialize)]
pub struct Lot {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lot_id: Option<String>,
    /// The acquisition date (for a short option, the day it was written).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acquired: Option<String>,
    /// Signed like the position.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quantity: Option<String>,
    /// Cost per share.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_basis: Option<Money>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub market_value: Option<Money>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gain: Option<Money>,
    /// `short` or `long`, as SoFi reports it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub term: Option<String>,
    /// The loss SoFi added to this lot's basis under the wash-sale rule
    /// (its own accounting, within SoFi only). Absent when zero.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wash_sale_adjustment: Option<Money>,
}

/// One `position-list/v1` row.
#[derive(Debug, Clone, Serialize)]
pub struct Position {
    /// The ticker; an option's OCC symbol (`ROOT  YYMMDDC00000000`).
    pub symbol: String,
    /// `EQUITY` or `OPTION`, else SoFi's own category.
    pub asset_type: String,
    /// Signed: a short option is negative.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quantity: Option<String>,
    /// Cost per share (per underlying share for an option).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub average_price: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub market_value: Option<Money>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_pl: Option<Money>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub day_pl: Option<Money>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The total basis; negative for a written option (the premium received).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost_basis: Option<Money>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub basis_known: Option<bool>,
    #[serde(flatten)]
    pub stamp: Stamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub underlying: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub put_call: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strike: Option<String>,
    /// SoFi's own symbol for the position, when it differs from `symbol`
    /// (an option's `"ABC   20310117P   15.000"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub broker_symbol: Option<String>,
    /// SoFi's security identifier (`EQUITY-XYZ`, `OPTION-ABC.…`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub security_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lots: Option<Vec<Lot>>,
}

/// The holdings read (`/wealth/backend/api/v1/holdings?accountId=…`) as
/// positions of `account`, each with its open lots from the unrealized-lots
/// read (`lots`, `None` when it was not read).
pub fn positions(holdings: &Value, stamp: &Stamp, lots: Option<&[Value]>) -> Vec<Position> {
    let mut out = Vec::new();
    let groups = holdings
        .get("assetGroups")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for g in &groups {
        let category = s(g, "categoryType").unwrap_or_default();
        for h in g
            .get("holdings")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
        {
            if let Some(p) = position(h, &category, stamp, lots) {
                out.push(p);
            }
        }
    }
    out
}

fn position(h: &Value, category: &str, stamp: &Stamp, lots: Option<&[Value]>) -> Option<Position> {
    let raw_symbol = s(h, "symbol")?;
    let security_id = s(h, "assetIdentifier");
    let contract = (category == "OPTION")
        .then(|| contract_from_holding_symbol(&raw_symbol))
        .flatten();
    let (symbol, broker_symbol) = match contract.as_ref().and_then(Contract::occ) {
        Some(occ) => (occ, Some(raw_symbol.clone())),
        None => (raw_symbol.clone(), None),
    };
    let quantity = h.get("quantity").and_then(decimal_of);
    let short = quantity.as_deref().is_some_and(|q| q.starts_with('-'));
    let cost_basis = h.get("totalCost").and_then(money_obj);
    let open_lots = lots.map(|all| {
        all.iter()
            .filter(|l| {
                security_id.is_some()
                    && l.pointer("/securityIdentifierResponse/securityIdentifier")
                        .and_then(Value::as_str)
                        == security_id.as_deref()
                    && stamp
                        .account_id
                        .as_deref()
                        .is_none_or(|a| l.get("account").and_then(Value::as_str) == Some(a))
            })
            .map(lot)
            .collect::<Vec<_>>()
    });
    Some(Position {
        symbol,
        asset_type: match category {
            "EQUITY" | "OPTION" => category.to_string(),
            "" => "UNKNOWN".to_string(),
            other => other.to_string(),
        },
        quantity,
        average_price: h.pointer("/averageCost/amount").and_then(decimal_of),
        market_value: h.get("currentValue").and_then(money_obj),
        open_pl: h
            .pointer("/performance/totalChangeAmount")
            .and_then(money_obj),
        day_pl: h
            .pointer("/performance/dayChangeAmount")
            .and_then(money_obj),
        description: s(h, "name"),
        basis_known: Some(cost_basis.is_some()),
        cost_basis,
        stamp: stamp.clone(),
        position_type: Some(if short { "SHORT" } else { "LONG" }.to_string()),
        underlying: contract.as_ref().map(|c| c.root.clone()),
        expires: contract.as_ref().map(|c| c.expires.clone()),
        put_call: contract.as_ref().map(|c| c.put_call.to_string()),
        strike: contract.as_ref().map(|c| c.strike.clone()),
        broker_symbol,
        security_id,
        lots: open_lots,
    })
}

/// Whether a position's lots add up to its quantity. A position read
/// without lots counts as covered.
pub fn lots_cover(p: &Position) -> bool {
    let Some(lots) = &p.lots else { return true };
    let Some(q) = p.quantity.as_deref().and_then(parse_micros) else {
        return false;
    };
    let sum: Option<i128> = lots
        .iter()
        .map(|l| l.quantity.as_deref().and_then(parse_micros))
        .sum();
    sum == Some(q)
}

fn lot(l: &Value) -> Lot {
    let adj = l.get("washSaleAdjustment").and_then(money_num);
    Lot {
        lot_id: s(l, "openLotId"),
        acquired: s(l, "openDate").and_then(|d| iso_day(&d)),
        quantity: l.get("quantity").and_then(decimal_of),
        price: l.get("avgCost").and_then(decimal_of),
        cost_basis: l.get("costBasis").and_then(money_num),
        market_value: l.get("value").and_then(money_num),
        gain: l.get("taxableGainLoss").and_then(money_num),
        term: s(l, "term").map(|t| t.to_ascii_lowercase()),
        wash_sale_adjustment: adj.filter(|m| m.amount != "0.00"),
    }
}

// ------------------------------------------------------------------ activity

/// One row of the activity feed, read from its display text: everything the
/// mapping needs, before the replay decides each trade's effect.
#[derive(Debug, Clone, PartialEq)]
pub struct Activity {
    pub id: String,
    pub date: Option<String>,
    pub title: String,
    pub status: Option<String>,
    pub subtitle: Option<String>,
    /// Labelled detail rows, label → text, in the row's order.
    pub details: Vec<(String, String)>,
    /// The signed cash effect (`amountPrefix` `+$`/`-$` on `amount`).
    pub amount_cents: Option<i64>,
    /// The regulatory and clearing fees the fee tooltip lists, summed.
    pub fee_cents: Option<i64>,
}

impl Activity {
    pub fn detail(&self, label: &str) -> Option<&str> {
        self.details
            .iter()
            .find(|(l, _)| l == label)
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.is_empty())
    }
}

/// One page of `order-activity-page` (`{ page: { groups: [ { title, items:
/// [...] } ] }, nextPage }`, or the first page's `{ content: {
/// firstPageResponse: {…} } }` wrapper): its rows, newest first, and the
/// next page's path.
pub fn activity_page(v: &Value) -> (Vec<Activity>, Option<String>) {
    let body = v.pointer("/content/firstPageResponse").unwrap_or(v);
    let mut rows = Vec::new();
    for g in body
        .pointer("/page/groups")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        let group_date = s(g, "title").and_then(|t| iso_from_long_date(&t));
        for it in g
            .get("items")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
        {
            if let Some(a) = activity(it, group_date.as_deref()) {
                rows.push(a);
            }
        }
    }
    (rows, s(body, "nextPage"))
}

fn activity(it: &Value, group_date: Option<&str>) -> Option<Activity> {
    let id = s(it, "id")?;
    let face = it.pointer("/content/content")?;
    let sheet = it.pointer("/content/onTap/content");
    let title = s(face, "title")?;
    let date = sheet
        .and_then(|c| s(c, "date"))
        .and_then(|d| iso_from_long_date(&d))
        .or_else(|| group_date.map(str::to_string));
    let mut details = Vec::new();
    let mut fee_cents: Option<i64> = None;
    for d in sheet
        .and_then(|c| c.get("details"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        let label = s(d, "title").or_else(|| d.get("content").and_then(|c| s(c, "title")));
        let Some(label) = label else { continue };
        let value = d
            .get("value")
            .or_else(|| d.pointer("/content/value"))
            .map(text_of)
            .unwrap_or_default();
        if let Some(tip) = d.pointer("/subtitle/tooltipContent") {
            for (name, amount) in fee_lines(tip) {
                if name.contains("Fee") {
                    if let Some(c) = cents_of_display(&amount) {
                        fee_cents = Some(fee_cents.unwrap_or(0) + c);
                    }
                }
            }
        }
        details.push((label, value.trim().to_string()));
    }
    let amount_cents = sheet.and_then(|c| {
        let n = decimal_of(c.get("amount")?)?;
        let m = parse_micros(&n)?;
        let cents = i64::try_from((m.abs() + 5_000) / 10_000).ok()?;
        match c.get("amountPrefix").and_then(Value::as_str) {
            Some(p) if p.starts_with('-') => Some(-cents),
            Some(p) if p.starts_with('+') => Some(cents),
            // No prefix: the sign of the number itself.
            _ => Some(if m < 0 { -cents } else { cents }),
        }
    });
    Some(Activity {
        id,
        date,
        title,
        status: sheet
            .and_then(|c| c.get("status"))
            .and_then(|st| s(st, "label")),
        subtitle: s(face, "subtitle"),
        details,
        amount_cents,
        fee_cents,
    })
}

/// The visible text of a sofi-ui node: its strings joined by spaces.
fn text_of(v: &Value) -> String {
    match v {
        Value::String(t) => t.clone(),
        Value::Object(o) => match o.get("content") {
            Some(c) => text_of(c),
            None => String::new(),
        },
        Value::Array(a) => a
            .iter()
            .map(text_of)
            .filter(|t| !t.trim().is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

/// The `label … $amount` rows of a fee tooltip: each sofi-ui `row` whose two
/// texts are a name and a dollar figure.
fn fee_lines(tip: &Value) -> Vec<(String, String)> {
    let mut out = Vec::new();
    fn walk(v: &Value, out: &mut Vec<(String, String)>) {
        match v {
            Value::Object(o) => {
                if o.get("sofi-ui").and_then(Value::as_str) == Some("row") {
                    if let Some(Value::Array(cells)) = o.get("content") {
                        let texts: Vec<String> = cells
                            .iter()
                            .map(text_of)
                            .map(|t| t.trim().to_string())
                            .filter(|t| !t.is_empty())
                            .collect();
                        if texts.len() == 2 && texts[1].contains('$') {
                            out.push((texts[0].clone(), texts[1].clone()));
                            return;
                        }
                    }
                }
                for x in o.values() {
                    walk(x, out);
                }
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    walk(tip, &mut out);
    out
}

// ------------------------------------------------------------------ transactions

/// The `split_ratio` object (PROFILES.md): new shares for every `old`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SplitRatio {
    pub new: String,
    pub old: String,
}

/// One `brokerage-transaction-list/v1` row.
#[derive(Debug, Clone, Serialize)]
pub struct Transaction {
    /// SoFi's activity id; a row the replay divided in two (a closing and an
    /// opening part) carries `:close` / `:open` after it.
    pub id: String,
    /// The activity's day (US Eastern).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    /// TRADE, RECEIVE_AND_DELIVER, DIVIDEND_OR_INTEREST, CASH_RECEIPT,
    /// CASH_DISBURSEMENT or OTHER.
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    /// Signed by direction: a buy is positive, a sale negative; contracts
    /// for an option.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quantity: Option<String>,
    /// The price SoFi shows (per share; per underlying share for an option).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price: Option<String>,
    /// The cash effect, signed (a buy is negative), after fees.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub net_amount: Option<Money>,
    /// OPENING or CLOSING, for a trade.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position_effect: Option<String>,
    /// On a corporate action or option event the family's word (`split`,
    /// `cash_in_lieu`, `expiration`, `assignment`, `exercise`); otherwise
    /// SoFi's own row kind (`limit buy`, `Dividend`, …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity_type: Option<String>,
    /// SoFi's title, on a row whose `activity_type` is the family's word.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub broker_activity: Option<String>,
    /// The action a `split` or `cash_in_lieu` row belongs to: its day and
    /// the ticker, the same on every leg. Opaque, scoped to the account.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corporate_action_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub split_ratio: Option<SplitRatio>,
    /// `assignment` or `exercise`, on the share leg an option event moved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub option_event: Option<String>,
    /// How SoFi names the security when it names no ticker (a split's old
    /// shares, `"SAMPLE ETF TR"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub broker_name: Option<String>,
    /// `position`, when `symbol` was not in the row and was read from the
    /// account's own history (a split leg named by the issuer's name only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol_source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(flatten)]
    pub stamp: Stamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fee: Option<Money>,
    /// `dividend` or `interest`, for DIVIDEND_OR_INTEREST rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub income_kind: Option<String>,
    /// `EQUITY` or `OPTION` on a trade or option event.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asset_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub underlying: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub put_call: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strike: Option<String>,
    /// Always `VALID`: canceled and unfilled orders are never rows.
    pub status: String,
}

/// What a row became, before the replay.
#[derive(Debug, Clone)]
enum Kind {
    /// A buy or sell of shares or contracts. `side` is +1 buy, -1 sell.
    Trade {
        side: i8,
        event: Option<&'static str>,
    },
    /// An option leg closed by `expiration`, `assignment` or `exercise`.
    OptionEvent(&'static str),
    /// One leg of a corporate action (signed shares).
    Split,
    /// Cash paid for a fractional share.
    CashInLieu,
    Income(&'static str),
    Cash,
}

/// Statuses that are rows: a fill, and the two option events. Anything else
/// (`Canceled`, an open or rejected order, one this code has not seen) is
/// not, and the caller counts the unseen ones.
pub fn status_is_row(status: Option<&str>) -> Option<bool> {
    match status {
        Some("Completed" | "Expired" | "Assigned" | "Exercised") => Some(true),
        Some("Canceled" | "Cancelled" | "Rejected" | "Pending" | "Open" | "Queued") => Some(false),
        _ => None,
    }
}

/// The SoFi words for an equity order's kind in a title (`"XYZ limit
/// sell"`), and the option event a few of them are.
fn equity_order_event(how: &str) -> Option<Option<&'static str>> {
    match how {
        "Assignment" => Some(Some("assignment")),
        "Exercise" => Some(Some("exercise")),
        _ if how
            .split(' ')
            .all(|w| w.chars().all(|c| c.is_ascii_alphabetic() || c == '-')) =>
        {
            Some(None)
        }
        _ => None,
    }
}

fn subtitle_price(sub: Option<&str>) -> Option<String> {
    let (_, p) = sub?.rsplit_once(" at $")?;
    let p = p.trim().replace(',', "");
    parse_micros(&p).map(|_| p)
}

/// A word that is a ticker (`XYZ`, `BRK.B`), not an issuer's name.
fn is_ticker(t: &str) -> bool {
    !t.is_empty()
        && t.len() <= 10
        && t.chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '.' || c == '/')
}

/// The feed rows a replay could not read, by reason.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Unread {
    /// Rows with a status this code does not read, left out.
    pub status: usize,
    /// Trades and option events whose quantity did not read, written as
    /// cash rows instead: every later effect of that symbol may be misread.
    pub quantity: usize,
}

/// Rows of one account's feed mapped to the family's rows, oldest first,
/// with each option trade's effect read from the replay. `feed` is the whole
/// history, newest first, as the pages arrive. Returns the rows and what
/// could not be read.
pub fn transactions(feed: &[Activity], stamp: &Stamp) -> (Vec<Transaction>, Unread) {
    let mut unread = Unread::default();
    let mut rows: Vec<(Activity, Kind)> = Vec::new();
    for a in feed.iter().rev() {
        match status_is_row(a.status.as_deref()) {
            Some(true) => {}
            Some(false) => continue,
            None => {
                unread.status += 1;
                continue;
            }
        }
        if let Some(k) = classify(a) {
            rows.push((a.clone(), k));
        }
    }
    let (out, quantity) = assign_effects(rows, stamp);
    unread.quantity = quantity;
    (out, unread)
}

fn classify(a: &Activity) -> Option<Kind> {
    let t = a.title.as_str();
    if let Some((_, _, _, _, rest)) = split_option_title(t) {
        return Some(match (rest, a.status.as_deref()) {
            ("buy", _) => Kind::Trade {
                side: 1,
                event: None,
            },
            ("sell", _) => Kind::Trade {
                side: -1,
                event: None,
            },
            ("Assigned", _) | (_, Some("Assigned")) => Kind::OptionEvent("assignment"),
            ("Exercised", _) | (_, Some("Exercised")) => Kind::OptionEvent("exercise"),
            (_, Some("Expired")) => Kind::OptionEvent("expiration"),
            _ => return None,
        });
    }
    match t {
        "Corporate Action" => {
            return Some(if a.detail("Quantity").is_some() {
                Kind::Split
            } else {
                Kind::CashInLieu
            })
        }
        "Dividend" => return Some(Kind::Income("dividend")),
        "Cash sweep payment" => return Some(Kind::Income("interest")),
        "Dividend Reinvestment" => {
            return Some(Kind::Trade {
                side: 1,
                event: None,
            })
        }
        _ => {}
    }
    if let Some((head, side)) = t.rsplit_once(' ') {
        let side = match side {
            "buy" => 1,
            "sell" => -1,
            _ => return Some(Kind::Cash),
        };
        if let Some((sym, how)) = head.split_once(' ') {
            if is_ticker(sym) {
                if let Some(event) = equity_order_event(how) {
                    return Some(Kind::Trade { side, event });
                }
            }
        }
    }
    Some(Kind::Cash)
}

/// The quantity a row moves, unsigned, in millionths.
fn qty_of(a: &Activity) -> Option<i128> {
    let raw = a.detail("Quantity").map(str::to_string).or_else(|| {
        // "3 contracts" / "12.5 shares at $…"
        a.subtitle
            .as_deref()?
            .split_whitespace()
            .next()
            .map(str::to_string)
    })?;
    parse_micros(&raw).map(i128::abs)
}

fn contract_of(a: &Activity) -> Option<Contract> {
    let (root, strike, pc, md, _) = split_option_title(&a.title)?;
    contract_from_title(
        root,
        strike,
        pc,
        md,
        a.detail("Expiration date"),
        a.date.as_deref(),
    )
}

fn money_cents(c: i64) -> Money {
    Money::from_cents(c)
}

/// The base row every kind fills in.
fn base(a: &Activity, kind: &str, stamp: &Stamp) -> Transaction {
    Transaction {
        id: a.id.clone(),
        date: a.date.clone(),
        kind: kind.to_string(),
        symbol: None,
        quantity: None,
        price: None,
        net_amount: a.amount_cents.map(money_cents),
        position_effect: None,
        activity_type: None,
        broker_activity: None,
        corporate_action_id: None,
        split_ratio: None,
        option_event: None,
        broker_name: None,
        symbol_source: None,
        description: Some(a.title.clone()),
        stamp: stamp.clone(),
        fee: a.fee_cents.map(money_cents),
        income_kind: None,
        asset_type: None,
        underlying: None,
        expires: None,
        put_call: None,
        strike: None,
        status: "VALID".into(),
    }
}

/// The order words of an equity title (`"limit buy"`), or the title.
fn sofi_kind(title: &str) -> String {
    match title.split_once(' ') {
        Some((sym, rest)) if is_ticker(sym) => rest.to_string(),
        _ => title.to_string(),
    }
}

/// Walk the rows oldest first, keeping each option contract's and each
/// ticker's position, and write the family rows:
///
/// - An option buy against a short position, or a sell against a long one,
///   is `CLOSING` up to that position; the rest is `OPENING`. A row that
///   crosses zero is divided into a closing and an opening part, its cash
///   and fees shared by quantity.
/// - A share buy is `OPENING` and a sale `CLOSING` (SoFi lends no shares to
///   sell short), the share leg of a call assignment included.
/// - A split leg that names the issuer instead of a ticker takes the ticker
///   of its action's other leg when the shares it removes are exactly that
///   ticker's position before the day (`symbol_source: "position"`).
fn assign_effects(rows: Vec<(Activity, Kind)>, stamp: &Stamp) -> (Vec<Transaction>, usize) {
    let mut quantity_unread = 0usize;
    let mut options: HashMap<String, i128> = HashMap::new();
    let mut shares: HashMap<String, i128> = HashMap::new();
    // Each day's corporate-action tickers, read ahead: a leg that names no
    // ticker joins the day's one named ticker.
    let mut action_tickers: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (a, k) in &rows {
        if matches!(k, Kind::Split | Kind::CashInLieu) {
            if let (Some(d), Some(name)) = (&a.date, a.detail("Name")) {
                if is_ticker(name) {
                    let v = action_tickers.entry(d.clone()).or_default();
                    if !v.iter().any(|x| x == name) {
                        v.push(name.to_string());
                    }
                }
            }
        }
    }
    // The position each ticker had when a day's corporate actions began.
    let mut before_action: HashMap<(String, String), i128> = HashMap::new();
    // The shares each day's unnamed legs removed, summed.
    let mut unnamed_removed: BTreeMap<String, i128> = BTreeMap::new();
    for (a, k) in &rows {
        if let (Kind::Split, Some(d)) = (k, &a.date) {
            let named = a.detail("Name").is_some_and(is_ticker);
            if !named {
                let q = a.detail("Quantity").and_then(parse_micros).unwrap_or(0);
                *unnamed_removed.entry(d.clone()).or_default() += q;
            }
        }
    }

    let mut out = Vec::new();
    for (a, k) in rows {
        match k {
            Kind::Trade { side, event } => {
                if let Some(c) = contract_of(&a) {
                    let Some(occ) = c.occ() else {
                        out.push(other_row(&a, stamp));
                        continue;
                    };
                    let Some(q) = qty_of(&a).filter(|q| *q > 0) else {
                        quantity_unread += 1;
                        out.push(other_row(&a, stamp));
                        continue;
                    };
                    let held = options.get(&occ).copied().unwrap_or(0);
                    // Contracts this row closes: against the opposite side.
                    let closing = if side > 0 && held < 0 {
                        q.min(-held)
                    } else if side < 0 && held > 0 {
                        q.min(held)
                    } else {
                        0
                    };
                    let opening = q - closing;
                    *options.entry(occ.clone()).or_default() += i128::from(side) * q;
                    let mut parts = Vec::new();
                    if closing > 0 {
                        parts.push(("CLOSING", closing));
                    }
                    if opening > 0 {
                        parts.push(("OPENING", opening));
                    }
                    let divided = parts.len() > 1;
                    let mut cash_left = a.amount_cents;
                    let mut fee_left = a.fee_cents;
                    for (i, (effect, part)) in parts.iter().enumerate() {
                        let last = i + 1 == parts.len();
                        let share = |total: Option<i64>, left: &mut Option<i64>| -> Option<i64> {
                            let t = total?;
                            if !divided {
                                return Some(t);
                            }
                            if last {
                                return *left;
                            }
                            let v = i64::try_from(i128::from(t) * part / q).ok()?;
                            *left = left.map(|l| l - v);
                            Some(v)
                        };
                        let cash = share(a.amount_cents, &mut cash_left);
                        let fee = share(a.fee_cents, &mut fee_left);
                        let mut t = base(&a, "TRADE", stamp);
                        if divided {
                            t.id = format!(
                                "{}:{}",
                                a.id,
                                if *effect == "CLOSING" {
                                    "close"
                                } else {
                                    "open"
                                }
                            );
                        }
                        t.symbol = Some(occ.clone());
                        t.quantity = Some(micros_str(i128::from(side) * part));
                        t.price = subtitle_price(a.subtitle.as_deref());
                        t.net_amount = cash.map(money_cents);
                        t.fee = fee.map(money_cents);
                        t.position_effect = Some((*effect).to_string());
                        t.activity_type = a.title.rsplit_once(' ').map(|(_, s)| s.to_string());
                        t.asset_type = Some("OPTION".into());
                        fill_contract(&mut t, &c);
                        out.push(t);
                    }
                } else {
                    let sym = if a.title == "Dividend Reinvestment" {
                        a.detail("Name").map(str::to_string).or_else(|| {
                            a.subtitle
                                .as_deref()?
                                .strip_prefix("To ")
                                .map(str::to_string)
                        })
                    } else {
                        a.title.split_once(' ').map(|(s, _)| s.to_string())
                    };
                    let Some(sym) = sym.filter(|s| is_ticker(s)) else {
                        out.push(other_row(&a, stamp));
                        continue;
                    };
                    let Some(q) = qty_of(&a).filter(|q| *q > 0) else {
                        quantity_unread += 1;
                        out.push(other_row(&a, stamp));
                        continue;
                    };
                    *shares.entry(sym.clone()).or_default() += i128::from(side) * q;
                    let mut t = base(&a, "TRADE", stamp);
                    t.symbol = Some(sym);
                    t.quantity = Some(micros_str(i128::from(side) * q));
                    t.price = subtitle_price(a.subtitle.as_deref())
                        .or_else(|| a.detail("Market price").map(|p| p.replace(['$', ','], "")));
                    t.position_effect = Some(if side > 0 { "OPENING" } else { "CLOSING" }.into());
                    t.activity_type = Some(sofi_kind(&a.title));
                    t.option_event = event.map(str::to_string);
                    t.asset_type = Some("EQUITY".into());
                    out.push(t);
                }
            }
            Kind::OptionEvent(event) => {
                let Some((c, occ)) = contract_of(&a).and_then(|c| c.occ().map(|o| (c, o))) else {
                    out.push(other_row(&a, stamp));
                    continue;
                };
                let Some(q) = qty_of(&a).filter(|q| *q > 0) else {
                    quantity_unread += 1;
                    out.push(other_row(&a, stamp));
                    continue;
                };
                let held = options.get(&occ).copied().unwrap_or(0);
                // The event closes the position, whichever side it is.
                let closed = q.min(held.abs());
                if held != 0 {
                    *options.entry(occ.clone()).or_default() -= held.signum() * closed;
                }
                let mut t = base(&a, "RECEIVE_AND_DELIVER", stamp);
                t.symbol = Some(occ);
                t.quantity = Some(micros_str(q));
                t.activity_type = Some(event.into());
                t.broker_activity = Some(a.title.clone());
                t.net_amount = Some(money_cents(a.amount_cents.unwrap_or(0)));
                t.asset_type = Some("OPTION".into());
                fill_contract(&mut t, &c);
                out.push(t);
            }
            Kind::Split => {
                let name = a.detail("Name").unwrap_or_default().to_string();
                let q = a.detail("Quantity").and_then(parse_micros);
                let day = a.date.clone().unwrap_or_default();
                let tickers = action_tickers.get(&day).cloned().unwrap_or_default();
                let mut t = base(&a, "RECEIVE_AND_DELIVER", stamp);
                t.activity_type = Some("split".into());
                t.broker_activity = Some(a.title.clone());
                t.quantity = q.map(micros_str);
                let (symbol, source) = if is_ticker(&name) {
                    (Some(name.clone()), None)
                } else if let [only] = tickers.as_slice() {
                    // The unnamed legs must remove exactly the ticker's
                    // position before the day's action.
                    let key = (day.clone(), only.clone());
                    let before = *before_action
                        .entry(key)
                        .or_insert_with(|| shares.get(only).copied().unwrap_or(0));
                    let removed = unnamed_removed.get(&day).copied().unwrap_or(0);
                    if before != 0 && removed == -before {
                        (Some(only.clone()), Some("position".to_string()))
                    } else {
                        (None, None)
                    }
                } else {
                    (None, None)
                };
                if !is_ticker(&name) && !name.is_empty() {
                    t.broker_name = Some(name.clone());
                }
                if let Some(sym) = &symbol {
                    before_action
                        .entry((day.clone(), sym.clone()))
                        .or_insert_with(|| shares.get(sym).copied().unwrap_or(0));
                    *shares.entry(sym.clone()).or_default() += q.unwrap_or(0);
                }
                t.symbol = symbol;
                t.symbol_source = source;
                if let [only] = tickers.as_slice() {
                    t.corporate_action_id = Some(format!("{day}:{only}"));
                }
                // SoFi's corporate-action rows carry no cash of their own.
                t.net_amount = None;
                t.asset_type = Some("EQUITY".into());
                out.push(t);
            }
            Kind::CashInLieu => {
                let day = a.date.clone().unwrap_or_default();
                let tickers = action_tickers.get(&day).cloned().unwrap_or_default();
                let mut t = base(&a, "RECEIVE_AND_DELIVER", stamp);
                t.activity_type = Some("cash_in_lieu".into());
                t.broker_activity = Some(a.title.clone());
                if let [only] = tickers.as_slice() {
                    t.symbol = Some(only.clone());
                    t.corporate_action_id = Some(format!("{day}:{only}"));
                }
                out.push(t);
            }
            Kind::Income(kind) => {
                let mut t = base(&a, "DIVIDEND_OR_INTEREST", stamp);
                t.income_kind = Some(kind.into());
                t.activity_type = Some(a.title.clone());
                t.symbol = a
                    .detail("Name")
                    .map(str::to_string)
                    .or_else(|| {
                        a.subtitle
                            .as_deref()?
                            .strip_prefix("From ")
                            .map(str::to_string)
                    })
                    .filter(|s| is_ticker(s));
                out.push(t);
            }
            Kind::Cash => out.push(other_row(&a, stamp)),
        }
    }
    (out, quantity_unread)
}

/// Each symbol's position at the end of `rows` (millionths; contracts for an
/// option), from its trades, split legs and option events. Zero positions
/// are left out.
pub fn ending_positions(rows: &[Transaction]) -> BTreeMap<String, i128> {
    let mut ending: BTreeMap<String, i128> = BTreeMap::new();
    for t in rows {
        let Some(sym) = &t.symbol else { continue };
        let q = t.quantity.as_deref().and_then(parse_micros).unwrap_or(0);
        match (t.kind.as_str(), t.activity_type.as_deref()) {
            ("TRADE", _) | ("RECEIVE_AND_DELIVER", Some("split")) => {
                *ending.entry(sym.clone()).or_default() += q
            }
            ("RECEIVE_AND_DELIVER", Some("expiration" | "assignment" | "exercise")) => {
                let e = ending.entry(sym.clone()).or_default();
                *e -= e.signum() * q.min(e.abs());
            }
            _ => {}
        }
    }
    ending.retain(|_, v| *v != 0);
    ending
}

/// Option contracts the history leaves open that SoFi now holds under an
/// adjusted root (a corporate action re-keyed `XYZ` to `XYZ1`): each pair
/// is (the history's OCC symbol, the held one). Same expiry, side, strike
/// and quantity; the held root is the history's followed by digits.
pub fn adjusted_contracts(rows: &[Transaction], held: &[Position]) -> Vec<(String, String)> {
    let ending = ending_positions(rows);
    let mut out = Vec::new();
    for (sym, q) in &ending {
        let Some(open) = rows
            .iter()
            .find(|t| t.symbol.as_ref() == Some(sym) && t.underlying.is_some())
        else {
            continue;
        };
        if held.iter().any(|p| &p.symbol == sym) {
            continue;
        }
        let root = open.underlying.as_deref().unwrap_or_default();
        for p in held {
            let Some(proot) = p.underlying.as_deref() else {
                continue;
            };
            let adjusted = proot.len() > root.len()
                && proot.starts_with(root)
                && proot[root.len()..].bytes().all(|b| b.is_ascii_digit());
            if adjusted
                && p.expires == open.expires
                && p.put_call == open.put_call
                && p.strike == open.strike
                && p.quantity.as_deref().and_then(parse_micros) == Some(*q)
            {
                out.push((sym.clone(), p.symbol.clone()));
            }
        }
    }
    out
}

fn fill_contract(t: &mut Transaction, c: &Contract) {
    t.underlying = Some(c.root.clone());
    t.expires = Some(c.expires.clone());
    t.put_call = Some(c.put_call.to_string());
    t.strike = Some(c.strike.clone());
}

/// A cash row: money in is CASH_RECEIPT, out CASH_DISBURSEMENT; a share
/// lending payment is OTHER (it is neither interest nor a dividend).
fn other_row(a: &Activity, stamp: &Stamp) -> Transaction {
    let kind = if a.title == "Share lending payment" {
        "OTHER"
    } else {
        match a.amount_cents {
            Some(c) if c < 0 => "CASH_DISBURSEMENT",
            Some(c) if c > 0 => "CASH_RECEIPT",
            _ => "OTHER",
        }
    };
    let mut t = base(a, kind, stamp);
    t.activity_type = Some(a.title.clone());
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture(name: &str) -> Value {
        let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn the_accounts_fixture_maps_to_an_account_row() {
        let rows = accounts(&fixture("invest_accounts.json"));
        assert_eq!(rows.len(), 1);
        let a = &rows[0];
        assert_eq!(a.id, "1111");
        assert_eq!(a.account_number.as_deref(), Some("1234"));
        assert_eq!(a.registration.as_deref(), Some("INDIVIDUAL"));
        assert_eq!(a.is_retirement, Some(false));
        assert!(a.kind.is_some());
        assert!(a.equity.is_some());
        let cash = cash_of(&fixture("invest_buying_power.json"));
        assert!(cash.is_some());
    }

    #[test]
    fn the_holdings_fixture_maps_options_to_occ_symbols_with_their_lots() {
        let lots = fixture("invest_open_lots.json")["lots"]
            .as_array()
            .unwrap()
            .clone();
        let stamp = Stamp::of(&accounts(&fixture("invest_accounts.json"))[0]);
        let rows = positions(&fixture("invest_holdings.json"), &stamp, Some(&lots));
        let syms: Vec<_> = rows.iter().map(|p| p.symbol.as_str()).collect();
        assert_eq!(
            syms,
            vec!["XYZ", "XYZ1  301220P00001000", "ABC   310117C00012500"]
        );
        let eq = &rows[0];
        assert_eq!(eq.asset_type, "EQUITY");
        assert_eq!(eq.quantity.as_deref(), Some("10.12345"));
        assert_eq!(eq.lots.as_ref().unwrap().len(), 2);
        assert!(lots_cover(eq));
        assert_eq!(
            eq.lots.as_ref().unwrap()[0]
                .wash_sale_adjustment
                .as_ref()
                .unwrap()
                .amount,
            "12.35"
        );
        assert_eq!(eq.stamp.account_id.as_deref(), Some("1111"));
        let adj = &rows[1];
        assert_eq!(adj.asset_type, "OPTION");
        assert_eq!(adj.position_type.as_deref(), Some("SHORT"));
        assert_eq!(adj.underlying.as_deref(), Some("XYZ1"));
        assert_eq!(
            adj.broker_symbol.as_deref(),
            Some("XYZ1  20301220P    1.000")
        );
        assert_eq!(adj.cost_basis.as_ref().unwrap().amount, "-150.00");
        assert!(lots_cover(adj));
        // The lot service has not caught up with this one.
        assert!(!lots_cover(&rows[2]));
    }

    #[test]
    fn the_activity_fixture_reads_every_row_kind() {
        let (feed, next) = activity_page(&fixture("invest_activity.json"));
        assert_eq!(feed.len(), 16);
        assert!(next
            .unwrap()
            .starts_with("/wealth/backend/api/v2/sofi-ui/order-activity-page?"));
        assert!(feed
            .iter()
            .all(|a| a.date.as_deref().is_some_and(|d| d.starts_with("2030-"))));
        // A fee tooltip sums its lines.
        assert!(feed.iter().any(|a| a.fee_cents.is_some_and(|c| c > 0)));
        let (rows, unread) = transactions(&feed, &Stamp::default());
        assert_eq!(unread, Unread::default());
        let has = |kind: &str, activity: &str| {
            rows.iter()
                .any(|t| t.kind == kind && t.activity_type.as_deref() == Some(activity))
        };
        assert!(has("RECEIVE_AND_DELIVER", "expiration"));
        assert!(has("RECEIVE_AND_DELIVER", "assignment"));
        assert!(has("RECEIVE_AND_DELIVER", "split"));
        assert!(has("DIVIDEND_OR_INTEREST", "Dividend"));
        assert!(has("DIVIDEND_OR_INTEREST", "Cash sweep payment"));
        assert!(has("TRADE", "Dividend Reinvestment"));
        assert!(has("TRADE", "market buy"));
        assert!(has("TRADE", "limit sell"));
        assert!(has("OTHER", "Share lending payment"));
        assert!(has("CASH_RECEIPT", "Deposit"));
        assert!(has("CASH_DISBURSEMENT", "Margin interest fee"));
        // The canceled order is no row.
        assert!(rows.iter().all(|t| t.status == "VALID"));
        assert_eq!(
            rows.iter()
                .filter(|t| t.asset_type.as_deref() == Some("OPTION") && t.kind == "TRADE")
                .count(),
            2
        );
        let share_leg = rows.iter().find(|t| t.option_event.is_some()).unwrap();
        assert_eq!(share_leg.option_event.as_deref(), Some("assignment"));
        let opt = rows
            .iter()
            .find(|t| t.kind == "TRADE" && t.asset_type.as_deref() == Some("OPTION"))
            .unwrap();
        assert_eq!(opt.symbol.as_ref().unwrap().len(), 21);
        assert!(opt.expires.as_deref().unwrap().starts_with("2030-"));
    }

    #[test]
    fn decimals_never_print_in_exponent_form() {
        assert_eq!(decimal_of(&json!(0.00001)).as_deref(), Some("0.00001"));
        assert_eq!(decimal_of(&json!(1234.5)).as_deref(), Some("1234.5"));
        assert_eq!(decimal_of(&json!("1,234.50")).as_deref(), Some("1234.50"));
        assert_eq!(decimal_of(&json!(-3)).as_deref(), Some("-3"));
        assert!(decimal_of(&json!("n/a")).is_none());
    }

    #[test]
    fn micros_round_trip_and_refuse_extra_precision() {
        assert_eq!(parse_micros("12.34567"), Some(12_345_670));
        assert_eq!(parse_micros("-9,999"), Some(-9_999_000_000));
        assert_eq!(parse_micros("+5"), Some(5_000_000));
        assert_eq!(parse_micros("1.1234567"), None);
        assert_eq!(parse_micros("1.1234560"), Some(1_123_456));
        assert_eq!(micros_str(-1_500_000), "-1.5");
        assert_eq!(micros_str(3_000_000), "3");
        assert_eq!(micros_str(10), "0.00001");
    }

    #[test]
    fn displayed_dollars_read_in_cents() {
        assert_eq!(cents_of_display("$1,234.56"), Some(123_456));
        assert_eq!(cents_of_display("-$0.05"), Some(-5));
        assert_eq!(cents_of_display("$0.001"), None);
    }

    #[test]
    fn long_dates_read_in_either_case() {
        assert_eq!(
            iso_from_long_date("March 3, 2030").as_deref(),
            Some("2030-03-03")
        );
        assert_eq!(
            iso_from_long_date("JANUARY 2, 2031").as_deref(),
            Some("2031-01-02")
        );
        assert!(iso_from_long_date("Smarch 1, 2030").is_none());
        assert!(iso_from_long_date("3/3/2030").is_none());
    }

    #[test]
    fn occ_symbols_pad_the_root_and_scale_the_strike() {
        let c = contract_from_holding_symbol("ABC   20310117P   12.000").unwrap();
        assert_eq!(c.occ().as_deref(), Some("ABC   310117P00012000"));
        let adj = contract_from_holding_symbol("XYZ1  20300621C    1.000").unwrap();
        assert_eq!(adj.root, "XYZ1");
        assert_eq!(adj.strike, "1");
        assert_eq!(adj.occ().as_deref(), Some("XYZ1  300621C00001000"));
        let half = Contract {
            root: "XYZ".into(),
            expires: "2031-01-17".into(),
            put_call: "CALL",
            strike: "2.5".into(),
        };
        assert_eq!(half.occ().as_deref(), Some("XYZ   310117C00002500"));
        assert!(contract_from_holding_symbol("XYZ").is_none());
    }

    #[test]
    fn titles_give_the_contract_and_its_year() {
        let (r, k, pc, md, rest) = split_option_title("ABC $12 Put 1/15 sell").unwrap();
        assert_eq!((r, k, pc, md, rest), ("ABC", "$12", "Put", "1/15", "sell"));
        let c = contract_from_title(r, k, pc, md, Some("January 17, 2031"), None).unwrap();
        assert_eq!(c.expires, "2031-01-17");
        // An expiry row has no Expiration date detail: the row's year.
        let c = contract_from_title("XYZ", "$15", "Put", "6/19", None, Some("2030-06-19")).unwrap();
        assert_eq!(c.expires, "2030-06-19");
        // A title with its own year.
        let c =
            contract_from_title("ABC", "$25", "Call", "1/8/31", None, Some("2030-06-01")).unwrap();
        assert_eq!(c.expires, "2031-01-08");
        assert!(split_option_title("XYZ market buy").is_none());
    }

    #[test]
    fn last4_keeps_only_the_tail() {
        assert_eq!(last4("ABC12345"), "2345");
        assert_eq!(last4("12"), "12");
    }

    fn act(
        id: &str,
        date: &str,
        title: &str,
        status: &str,
        details: &[(&str, &str)],
        amount: Option<i64>,
    ) -> Activity {
        Activity {
            id: id.into(),
            date: Some(date.into()),
            title: title.into(),
            status: Some(status.into()),
            subtitle: None,
            details: details
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
            amount_cents: amount,
            fee_cents: None,
        }
    }

    #[test]
    fn a_trade_whose_quantity_does_not_read_is_counted_not_guessed() {
        let feed = vec![
            act(
                "2",
                "2030-06-14",
                "XYZ $10 Put 6/21 sell",
                "Completed",
                &[("Quantity", "n/a"), ("Expiration date", "June 21, 2030")],
                Some(500),
            ),
            act(
                "1",
                "2030-06-13",
                "XYZ market buy",
                "Completed",
                &[],
                Some(-1000),
            ),
        ];
        let (rows, unread) = transactions(&feed, &Stamp::default());
        assert_eq!(unread.quantity, 2);
        // Written as cash rows, never as a trade of zero.
        assert!(rows.iter().all(|t| t.kind != "TRADE"), "{rows:?}");
        assert!(rows.iter().all(|t| t.quantity.is_none()));
    }

    #[test]
    fn option_effects_follow_the_position() {
        // Newest first, as the feed serves it.
        let feed = vec![
            act(
                "4",
                "2030-06-21",
                "XYZ $10 Put 6/21",
                "Expired",
                &[("Quantity", "1")],
                Some(0),
            ),
            act(
                "3",
                "2030-06-14",
                "XYZ $10 Put 6/21 buy",
                "Completed",
                &[("Quantity", "3"), ("Expiration date", "June 21, 2030")],
                Some(-300),
            ),
            act(
                "2",
                "2030-06-13",
                "XYZ $10 Put 6/21 sell",
                "Completed",
                &[("Quantity", "2"), ("Expiration date", "June 21, 2030")],
                Some(500),
            ),
            act(
                "1",
                "2030-06-12",
                "XYZ $10 Put 6/21 sell",
                "Canceled",
                &[("Quantity", "2")],
                None,
            ),
        ];
        let (rows, unread) = transactions(&feed, &Stamp::default());
        assert_eq!(unread, Unread::default());
        let got: Vec<_> = rows
            .iter()
            .map(|t| {
                (
                    t.id.as_str(),
                    t.kind.as_str(),
                    t.quantity.as_deref(),
                    t.position_effect.as_deref(),
                    t.net_amount.as_ref().map(|m| m.amount.as_str()),
                )
            })
            .collect();
        assert_eq!(
            got,
            vec![
                ("2", "TRADE", Some("-2"), Some("OPENING"), Some("5.00")),
                // Buying 3 against a short of 2: 2 close, 1 opens long.
                (
                    "3:close",
                    "TRADE",
                    Some("2"),
                    Some("CLOSING"),
                    Some("-2.00")
                ),
                ("3:open", "TRADE", Some("1"), Some("OPENING"), Some("-1.00")),
                ("4", "RECEIVE_AND_DELIVER", Some("1"), None, Some("0.00")),
            ]
        );
        assert_eq!(rows[3].activity_type.as_deref(), Some("expiration"));
        assert_eq!(rows[0].symbol.as_deref(), Some("XYZ   300621P00010000"));
    }

    #[test]
    fn an_assignment_posts_the_option_leg_and_marks_the_share_leg() {
        let feed = vec![
            act(
                "3",
                "2030-03-20",
                "XYZ Assignment buy",
                "Completed",
                &[("Quantity", "100"), ("Order type", "Buy from assignment")],
                Some(-400000),
            ),
            act(
                "2",
                "2030-03-20",
                "XYZ $20 Put 3/20 Assigned",
                "Assigned",
                &[("Quantity", "1")],
                Some(0),
            ),
            act(
                "1",
                "2030-03-02",
                "XYZ $20 Put 3/20 sell",
                "Completed",
                &[("Quantity", "1"), ("Expiration date", "March 20, 2030")],
                Some(5000),
            ),
        ];
        let (rows, _) = transactions(&feed, &Stamp::default());
        assert_eq!(rows[1].kind, "RECEIVE_AND_DELIVER");
        assert_eq!(rows[1].activity_type.as_deref(), Some("assignment"));
        assert_eq!(rows[2].kind, "TRADE");
        assert_eq!(rows[2].option_event.as_deref(), Some("assignment"));
        assert_eq!(rows[2].position_effect.as_deref(), Some("OPENING"));
        assert_eq!(rows[2].symbol.as_deref(), Some("XYZ"));
    }

    #[test]
    fn a_split_leg_named_by_issuer_takes_the_ticker_its_position_proves() {
        let feed = vec![
            act(
                "6",
                "2030-06-12",
                "Corporate Action",
                "Completed",
                &[("Name", "XYZ"), ("Quantity", "+20")],
                Some(0),
            ),
            act(
                "5",
                "2030-06-12",
                "Corporate Action",
                "Completed",
                &[("Name", "EXAMPLE TR"), ("Quantity", "-100")],
                Some(0),
            ),
            act(
                "4",
                "2030-06-12",
                "Corporate Action",
                "Completed",
                &[("Name", "EXAMPLE TR"), ("Quantity", "-100")],
                Some(0),
            ),
            act(
                "3",
                "2030-06-12",
                "Corporate Action",
                "Completed",
                &[("Name", "XYZ"), ("Quantity", "+20")],
                Some(0),
            ),
            act(
                "2",
                "2030-05-02",
                "XYZ limit buy",
                "Completed",
                &[("Quantity", "150")],
                Some(-15000),
            ),
            act(
                "1",
                "2030-03-02",
                "XYZ market buy",
                "Completed",
                &[("Quantity", "50")],
                Some(-5000),
            ),
        ];
        let (rows, _) = transactions(&feed, &Stamp::default());
        let legs: Vec<_> = rows
            .iter()
            .filter(|t| t.activity_type.as_deref() == Some("split"))
            .collect();
        assert_eq!(legs.len(), 4);
        for l in &legs {
            assert_eq!(l.symbol.as_deref(), Some("XYZ"));
            assert_eq!(l.corporate_action_id.as_deref(), Some("2030-06-12:XYZ"));
            assert!(l.net_amount.is_none());
        }
        let removed: Vec<_> = legs
            .iter()
            .filter(|l| l.quantity.as_deref() == Some("-100"))
            .collect();
        assert_eq!(removed.len(), 2);
        assert!(removed
            .iter()
            .all(|l| l.symbol_source.as_deref() == Some("position")
                && l.broker_name.as_deref() == Some("EXAMPLE TR")));
    }

    #[test]
    fn a_split_leg_that_does_not_match_the_position_stays_unnamed() {
        let feed = vec![
            act(
                "3",
                "2030-06-12",
                "Corporate Action",
                "Completed",
                &[("Name", "XYZ"), ("Quantity", "+20")],
                Some(0),
            ),
            act(
                "2",
                "2030-06-12",
                "Corporate Action",
                "Completed",
                &[("Name", "EXAMPLE TR"), ("Quantity", "-90")],
                Some(0),
            ),
            act(
                "1",
                "2030-03-02",
                "XYZ market buy",
                "Completed",
                &[("Quantity", "100")],
                Some(-10000),
            ),
        ];
        let (rows, _) = transactions(&feed, &Stamp::default());
        let old = rows
            .iter()
            .find(|t| t.quantity.as_deref() == Some("-90"))
            .unwrap();
        assert!(old.symbol.is_none());
        assert_eq!(old.corporate_action_id.as_deref(), Some("2030-06-12:XYZ"));
    }

    #[test]
    fn unknown_statuses_are_counted_not_guessed() {
        let feed = vec![act(
            "1",
            "2030-06-01",
            "XYZ limit buy",
            "Partially filled",
            &[("Quantity", "1")],
            Some(-100),
        )];
        let (rows, unread) = transactions(&feed, &Stamp::default());
        assert!(rows.is_empty());
        assert_eq!(unread.status, 1);
    }

    #[test]
    fn cash_and_income_rows_keep_sofi_words() {
        let mut div = act(
            "2",
            "2030-10-01",
            "Dividend",
            "Completed",
            &[("Name", "XYZ")],
            Some(12_34),
        );
        div.subtitle = Some("From XYZ".into());
        let fee = act(
            "1",
            "2030-09-01",
            "Margin interest fee",
            "Completed",
            &[],
            Some(-500),
        );
        let (rows, _) = transactions(&[div, fee], &Stamp::default());
        assert_eq!(rows[0].kind, "CASH_DISBURSEMENT");
        assert_eq!(
            rows[0].activity_type.as_deref(),
            Some("Margin interest fee")
        );
        assert_eq!(rows[1].kind, "DIVIDEND_OR_INTEREST");
        assert_eq!(rows[1].income_kind.as_deref(), Some("dividend"));
        assert_eq!(rows[1].symbol.as_deref(), Some("XYZ"));
    }
}

/// A check over live captures kept outside the repository: set
/// `SFI_LIVE_CAPTURES` to a directory holding the activity pages
/// (`act-*.json`) and one holdings read (`holdings.json`), each saved as
/// `{ "body": "<the response text>" }`. It replays the whole feed and
/// compares every ending position with SoFi's holdings. It prints counts
/// and symbols only, never an amount.
#[cfg(test)]
mod live_capture {
    use super::*;
    use std::collections::BTreeMap;

    fn body(path: &std::path::Path) -> Value {
        let wrapper: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        serde_json::from_str(wrapper["body"].as_str().unwrap()).unwrap()
    }

    #[test]
    fn replay_ends_at_the_holdings() {
        let Ok(dir) = std::env::var("SFI_LIVE_CAPTURES") else {
            return;
        };
        let dir = std::path::Path::new(&dir);
        let mut pages: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("act-"))
            .collect();
        pages.sort();
        let mut feed = Vec::new();
        for p in &pages {
            feed.extend(activity_page(&body(p)).0);
        }
        let (rows, unread) = transactions(&feed, &Stamp::default());
        let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
        for t in &rows {
            *kinds
                .entry(format!(
                    "{} {} {}",
                    t.kind,
                    t.activity_type.as_deref().unwrap_or("-"),
                    t.position_effect.as_deref().unwrap_or("")
                ))
                .or_default() += 1;
        }
        println!(
            "feed {} rows, unread {unread:?}, out {}",
            feed.len(),
            rows.len()
        );
        for (k, n) in &kinds {
            println!("  {n:4} {k}");
        }
        for t in rows
            .iter()
            .filter(|t| t.activity_type.as_deref() == Some("split"))
        {
            println!(
                "  split {:?} {:?} src {:?} id {:?} sign {}",
                t.date,
                t.symbol,
                t.symbol_source,
                t.corporate_action_id,
                if t.quantity.as_deref().unwrap_or("").starts_with('-') {
                    "-"
                } else {
                    "+"
                }
            );
        }
        let ending = ending_positions(&rows);
        let held_positions = positions(&body(&dir.join("holdings.json")), &Stamp::default(), None);
        println!("adjusted: {:?}", adjusted_contracts(&rows, &held_positions));
        let held: BTreeMap<String, i128> = held_positions
            .into_iter()
            .map(|p| {
                (
                    p.symbol,
                    p.quantity.as_deref().and_then(parse_micros).unwrap(),
                )
            })
            .collect();
        let mut mismatched = Vec::new();
        for k in ending
            .keys()
            .chain(held.keys())
            .collect::<std::collections::BTreeSet<_>>()
        {
            if ending.get(k) != held.get(k) {
                mismatched.push(format!(
                    "{k}: replay {} held {}",
                    ending
                        .get(k)
                        .map_or("none".into(), |v| if *v < 0 { "short" } else { "long" }
                            .to_string()),
                    held.get(k)
                        .map_or("none".into(), |v| if *v < 0 { "short" } else { "long" }
                            .to_string())
                ));
            }
        }
        println!("mismatched: {mismatched:#?}");
    }
}
