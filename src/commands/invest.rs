//! `sfi invest …`: SoFi Invest, the brokerage, on the family brokerage
//! profile (`brokerage-account-list/v1`, `position-list/v1`,
//! `brokerage-transaction-list/v1`). The mapping is `crate::invest`; this
//! module reads SoFi's endpoints (docs/api.md §3.7) and emits.
//!
//! Every Invest account of the login is read; each row names its account.
//! The global `-a/--account` selects a bank account and is not read here.

use pk_cli_core::{output, CliError, RangeArgs};
use serde::Serialize;
use serde_json::Value;

use crate::client::Session;
use crate::commands::{date_within, Ctx};
use crate::invest::{self, Account, Activity, Position, Stamp, Transaction};

pub const ACCOUNTS_PATH: &str = "/wealth/backend/api/v1/user/accounts";
pub const BUYING_POWER_PATH: &str = "/wealth/backend/api/v2/buying-power";
pub const HOLDINGS_PATH: &str = "/wealth/backend/api/v1/holdings";
pub const OPEN_LOTS_PATH: &str = "/wealth/backend/api/v1/performance/unrealized/lots";
pub const ACTIVITY_PATH: &str = "/wealth/backend/api/v2/sofi-ui/order-activity-page";

/// Rows per activity page. The web app asks for 20; 50 answered live.
const ACTIVITY_PAGE_SIZE: u32 = 50;
/// A ceiling on activity pages per account (50 rows each), so a cursor that
/// never ends cannot turn one read into thousands of requests. Reaching it
/// is a list warning, never a silent cut.
const MAX_ACTIVITY_PAGES: usize = 200;
/// A ceiling on open-lot pages.
const MAX_LOT_PAGES: usize = 50;

/// The transaction types `--type` takes: the family's vocabulary, as
/// `crate::invest::Transaction::kind` writes it.
pub const TYPES: &[&str] = &[
    "TRADE",
    "RECEIVE_AND_DELIVER",
    "DIVIDEND_OR_INTEREST",
    "CASH_RECEIPT",
    "CASH_DISBURSEMENT",
    "OTHER",
];

/// A list warning: the list may be short, or a row was not read.
#[derive(Debug, Clone, Serialize)]
pub struct Warning {
    pub code: String,
    pub message: String,
    /// The account the warning is about, SoFi's id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
    /// For `adjusted-contract`: the symbol the history opened.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    /// For `adjusted-contract`: the symbol the holdings carry now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adjusted_symbol: Option<String>,
}

impl Warning {
    fn new(code: &str, message: String) -> Self {
        Warning {
            code: code.into(),
            message,
            account_id: None,
            symbol: None,
            adjusted_symbol: None,
        }
    }

    fn on(mut self, a: &Account) -> Self {
        self.account_id = Some(a.id.clone());
        self
    }
}

/// The list envelope: `Paged`'s fields plus `warnings`, which says a list
/// may be incomplete (absent when there are none). Local because sfi pins
/// cli-common v0.27.0, whose `Paged` has no `warnings`; it becomes
/// `Paged::warn` when the pin moves past it.
#[derive(Debug, Serialize)]
pub struct List<T> {
    pub schema: String,
    pub items: Vec<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<Warning>,
}

impl<T: Serialize> List<T> {
    fn new(record: &str, items: Vec<T>, warnings: Vec<Warning>) -> Self {
        List {
            schema: format!("{record}-list/v1"),
            items,
            total: None,
            warnings,
        }
    }

    fn emit(&self, ctx: &Ctx) -> Result<(), CliError> {
        let v = serde_json::to_value(self)
            .map_err(|e| CliError::Other(format!("the list did not serialize: {e}")))?;
        if ctx.common.json {
            output::json(&v);
            return Ok(());
        }
        if let Some(items) = v.get("items").and_then(Value::as_array) {
            output::table(items);
        }
        if !ctx.common.quiet {
            for w in &self.warnings {
                eprintln!("warning: {} ({})", w.message, w.code);
            }
        }
        Ok(())
    }
}

/// Check `--type` values before anything reads the keychain or the network.
pub fn validate_types(types: &[String]) -> Result<(), CliError> {
    for t in types {
        if !TYPES.contains(&t.to_ascii_uppercase().as_str()) {
            return Err(CliError::Usage(format!(
                "unknown --type `{t}`: use one of {}",
                TYPES.join(", ")
            )));
        }
    }
    Ok(())
}

fn get(
    ctx: &Ctx,
    session: &Session,
    path: &str,
    query: &[(&str, String)],
) -> Result<Value, CliError> {
    ctx.sofi.get(session, &ctx.sofi.url(path), query)
}

/// Every Invest account of the login, and a warning when a row did not
/// read. A list none of whose rows reads is an error, never an empty login.
pub fn fetch_accounts(
    ctx: &Ctx,
    session: &Session,
) -> Result<(Vec<Account>, Vec<Warning>), CliError> {
    let raw = get(ctx, session, ACCOUNTS_PATH, &[])?;
    let Some(rows) = raw.as_array() else {
        return Err(CliError::Upstream(
            "the Invest accounts read did not answer a list (docs/api.md §3.7)".into(),
        ));
    };
    let accounts = invest::accounts(&raw);
    let skipped = rows.len() - accounts.len();
    if skipped > 0 && accounts.is_empty() {
        return Err(CliError::Upstream(format!(
            "none of the {skipped} Invest account row(s) carried an account id sfi reads \
             (docs/api.md §3.7)"
        )));
    }
    let mut warnings = Vec::new();
    if skipped > 0 {
        warnings.push(Warning::new(
            "account-unread",
            format!(
                "{skipped} Invest account row(s) carried no account id sfi reads and are left out"
            ),
        ));
    }
    Ok((accounts, warnings))
}

fn with_cash(ctx: &Ctx, session: &Session, accounts: &mut [Account]) -> Vec<Warning> {
    let mut warnings = Vec::new();
    for a in accounts.iter_mut() {
        match get(
            ctx,
            session,
            BUYING_POWER_PATH,
            &[("accountId", a.id.clone())],
        ) {
            Ok(bp) => a.cash = invest::cash_of(&bp),
            Err(e) => warnings.push(
                Warning::new(
                    "cash-unread",
                    format!("account {}: cash not read: {e}", show(a)),
                )
                .on(a),
            ),
        }
    }
    warnings
}

/// An account as messages name it: its last four, else SoFi's id.
fn show(a: &Account) -> String {
    a.account_number
        .as_ref()
        .map(|n| format!("…{n}"))
        .unwrap_or_else(|| a.id.clone())
}

/// The accounts the position read covers: the open ones, and a closed one
/// only while it still reports equity. The transaction read covers every
/// account, since a closed account's history outlives its balance.
fn readable(accounts: Vec<Account>) -> Vec<Account> {
    accounts
        .into_iter()
        .filter(|a| a.open != Some(false) || a.equity.as_ref().is_some_and(|m| m.amount != "0.00"))
        .collect()
}

pub fn accounts_list(ctx: &Ctx) -> Result<(), CliError> {
    let session = ctx.session()?;
    let (mut accounts, mut warnings) = fetch_accounts(ctx, &session)?;
    warnings.extend(with_cash(ctx, &session, &mut accounts));
    List::new("brokerage-account", accounts, warnings).emit(ctx)
}

/// Every open lot of the login, all pages.
fn fetch_open_lots(ctx: &Ctx, session: &Session) -> Result<(Vec<Value>, bool), CliError> {
    let mut lots = Vec::new();
    let mut token: Option<String> = None;
    for _ in 0..MAX_LOT_PAGES {
        let mut q = vec![
            ("timePeriod", "ALL_TIME".to_string()),
            ("pageSize", "50".to_string()),
        ];
        if let Some(t) = &token {
            q.push(("pageToken", t.clone()));
        }
        let page = get(ctx, session, OPEN_LOTS_PATH, &q)?;
        if let Some(rows) = page.get("lots").and_then(Value::as_array) {
            lots.extend(rows.iter().cloned());
        }
        match page.get("nextPageToken").and_then(Value::as_str) {
            Some(t) if !t.is_empty() => token = Some(t.to_string()),
            _ => return Ok((lots, false)),
        }
    }
    Ok((lots, true))
}

pub fn positions_list(ctx: &Ctx, with_lots: bool) -> Result<(), CliError> {
    let session = ctx.session()?;
    let (accounts, mut warnings) = fetch_accounts(ctx, &session)?;
    let accounts = readable(accounts);
    let lots = if with_lots {
        match fetch_open_lots(ctx, &session) {
            Ok((lots, capped)) => {
                if capped {
                    warnings.push(Warning::new(
                        "lots-truncated",
                        format!(
                            "open lots stopped at {MAX_LOT_PAGES} pages; some positions may lack lots"
                        ),
                    ));
                }
                Some(lots)
            }
            Err(e) if e.is_auth() => return Err(e),
            Err(e) => {
                warnings.push(Warning::new(
                    "lots-unread",
                    format!("open lots not read: {e}"),
                ));
                None
            }
        }
    } else {
        None
    };
    let mut items: Vec<Position> = Vec::new();
    for a in &accounts {
        let holdings = get(ctx, &session, HOLDINGS_PATH, &[("accountId", a.id.clone())])?;
        if holdings.get("assetGroups").is_none() {
            return Err(CliError::Upstream(format!(
                "account {}: the holdings read answered without `assetGroups` (docs/api.md §3.7)",
                show(a)
            )));
        }
        items.extend(invest::positions(&holdings, &Stamp::of(a), lots.as_deref()));
    }
    if lots.is_some() {
        let short: Vec<String> = items
            .iter()
            .filter(|p| !invest::lots_cover(p))
            .map(|p| p.symbol.trim().to_string())
            .collect();
        if !short.is_empty() {
            warnings.push(Warning::new(
                "lots-incomplete",
                format!(
                    "SoFi's open lots do not add up to the position for {} (its lot service \
                     trails the holdings); the position's own quantity and cost basis stand",
                    short.join(", ")
                ),
            ));
        }
    }
    List::new("position", items, warnings).emit(ctx)
}

/// One account's whole activity feed, newest first, and whether the page
/// ceiling stopped it.
pub fn fetch_activity(
    ctx: &Ctx,
    session: &Session,
    account_id: &str,
) -> Result<(Vec<Activity>, bool), CliError> {
    let mut rows = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut page = get(
        ctx,
        session,
        ACTIVITY_PATH,
        &[
            ("accountIds", account_id.to_string()),
            ("presetDateRange", "all-time".to_string()),
            ("pageSize", ACTIVITY_PAGE_SIZE.to_string()),
        ],
    )?;
    for _ in 0..MAX_ACTIVITY_PAGES {
        if page.pointer("/page/groups").is_none()
            && page.pointer("/content/firstPageResponse").is_none()
        {
            return Err(CliError::Upstream(
                "the Invest activity read answered without `page.groups` (docs/api.md §3.7)".into(),
            ));
        }
        let (batch, next) = invest::activity_page(&page);
        for a in batch {
            // A row on two pages (the cursor overlapping) is read once.
            if seen.insert(a.id.clone()) {
                rows.push(a);
            }
        }
        let Some(next) = next else {
            return Ok((rows, false));
        };
        // The cursor is a path on SoFi's own host; anything else is not
        // followed, so the session cookie never goes elsewhere.
        if !is_activity_page(&next) {
            return Err(CliError::Upstream(format!(
                "the Invest activity read pointed its next page outside {ACTIVITY_PATH}; not followed"
            )));
        }
        let url = ctx.sofi.url(&next);
        page = ctx.sofi.get(session, &url, &[])?;
    }
    Ok((rows, true))
}

/// Whether a `nextPage` cursor is a further page of the activity read: a
/// path that is exactly [`ACTIVITY_PATH`] with a query, and nothing that
/// could reach another path or host once joined to SoFi's origin.
fn is_activity_page(next: &str) -> bool {
    let (path, query) = next.split_once('?').unwrap_or((next, ""));
    path == ACTIVITY_PATH
        && !query.contains('#')
        && !next.contains("..")
        && !next.contains('\\')
        && !next.chars().any(char::is_whitespace)
}

pub fn transactions_list(ctx: &Ctx, range: &RangeArgs, types: &[String]) -> Result<(), CliError> {
    let session = ctx.session()?;
    let (accounts, mut warnings) = fetch_accounts(ctx, &session)?;
    let wanted: Vec<String> = types.iter().map(|t| t.to_ascii_uppercase()).collect();
    let mut items: Vec<Transaction> = Vec::new();
    for a in &accounts {
        let (feed, capped) = fetch_activity(ctx, &session, &a.id)?;
        if capped {
            warnings.push(
                Warning::new(
                    "truncated",
                    format!(
                        "account {}: the activity read stopped at {MAX_ACTIVITY_PAGES} pages; older \
                         rows are missing and opening/closing may be misread",
                        show(a)
                    ),
                )
                .on(a),
            );
        }
        // The replay reads the whole history; the window applies after it.
        let (rows, unread) = invest::transactions(&feed, &Stamp::of(a));
        if unread.status > 0 {
            warnings.push(
                Warning::new(
                    "status-unread",
                    format!(
                        "account {}: {} activity row(s) carry a status sfi does not read \
                         (docs/api.md §3.7) and are left out",
                        show(a),
                        unread.status
                    ),
                )
                .on(a),
            );
        }
        if unread.quantity > 0 {
            warnings.push(
                Warning::new(
                    "quantity-unread",
                    format!(
                        "account {}: {} trade or option event row(s) carry no quantity sfi reads; \
                         each is written as a cash row, and later opening/closing of its symbol \
                         may be misread",
                        show(a),
                        unread.quantity
                    ),
                )
                .on(a),
            );
        }
        // An option the history leaves open that SoFi now holds under an
        // adjusted root: the feed has no row for the re-keying.
        match get(ctx, &session, HOLDINGS_PATH, &[("accountId", a.id.clone())]) {
            Ok(h) => {
                let held = invest::positions(&h, &Stamp::of(a), None);
                for (was, now) in invest::adjusted_contracts(&rows, &held) {
                    let mut w = Warning::new(
                        "adjusted-contract",
                        format!(
                            "account {}: {was} opened in this history is held now as the adjusted \
                             contract {now} (a corporate action re-keyed it); SoFi's feed has no \
                             row for the change",
                            show(a)
                        ),
                    )
                    .on(a);
                    w.symbol = Some(was);
                    w.adjusted_symbol = Some(now);
                    warnings.push(w);
                }
            }
            Err(e) if e.is_auth() => return Err(e),
            Err(e) => warnings.push(
                Warning::new(
                    "adjusted-unchecked",
                    format!(
                        "account {}: holdings not read, so adjusted option contracts were not \
                         checked: {e}",
                        show(a)
                    ),
                )
                .on(a),
            ),
        }
        let undated = rows.iter().filter(|t| t.date.is_none()).count();
        if undated > 0 {
            warnings.push(
                Warning::new(
                    "undated",
                    format!(
                        "account {}: {undated} row(s) carry no date and are left out",
                        show(a)
                    ),
                )
                .on(a),
            );
        }
        items.extend(rows.into_iter().filter(|t| {
            t.date
                .as_deref()
                .is_some_and(|d| date_within(d, range.since.as_deref(), range.until.as_deref()))
                && (wanted.is_empty() || wanted.contains(&t.kind))
        }));
    }
    // Oldest first, each account's rows in the order its replay read them.
    items.sort_by(|x, y| x.date.cmp(&y.date));
    let total = items.len();
    if let Some(n) = range.limit {
        // The N most recent.
        let skip = items.len().saturating_sub(n as usize);
        items.drain(..skip);
    }
    let mut list = List::new("brokerage-transaction", items, warnings);
    list.total = Some(total as u64);
    list.emit(ctx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_further_activity_page_is_followed() {
        assert!(is_activity_page(&format!(
            "{ACTIVITY_PATH}?cursor=abc&pageSize=50"
        )));
        for hostile in [
            format!("{ACTIVITY_PATH}/../../x?cursor=1"),
            format!("{ACTIVITY_PATH}-other?cursor=1"),
            format!("{ACTIVITY_PATH}?cursor=../x"),
            format!("{ACTIVITY_PATH}?a=1#frag"),
            "https://elsewhere.example/x".to_string(),
            "//elsewhere.example/x".to_string(),
        ] {
            assert!(!is_activity_page(&hostile), "{hostile}");
        }
    }

    #[test]
    fn types_validate_case_insensitively() {
        assert!(validate_types(&["trade".into(), "RECEIVE_AND_DELIVER".into()]).is_ok());
        assert!(validate_types(&["BUY".into()]).is_err());
    }

    #[test]
    fn the_envelope_tags_its_schema_and_omits_empty_warnings() {
        let list: List<u8> = List::new("brokerage-transaction", vec![], vec![]);
        let v = serde_json::to_value(&list).unwrap();
        assert_eq!(v["schema"], "brokerage-transaction-list/v1");
        assert!(v.get("warnings").is_none());
        assert!(v.get("total").is_none());
    }
}
