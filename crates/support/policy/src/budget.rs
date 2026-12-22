//! Conservative daily reservations. Every attempt, including retries, consumes its
//! declared maximum. The administrator supplies ceilings for each billable route.
use super::current;
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, TransactionBehavior, params};
use serde::Deserialize;
use std::{
    future::Future,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Limits {
    database: PathBuf,
    profile: Option<Cap>,
    workspace: Option<Cap>,
    routes: Vec<Rate>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rate {
    provider: String,
    model: String,
    max_tokens: i64,
    max_micro_usd: Option<i64>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cap {
    tokens: Option<i64>,
    micro_usd: Option<i64>,
}

impl Limits {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!(
            self.database.is_absolute() && (self.profile.is_some() || self.workspace.is_some()),
            "Incomplete budget settings"
        );
        for cap in [&self.profile, &self.workspace].into_iter().flatten() {
            ensure!(
                cap.tokens.or(cap.micro_usd).is_some()
                    && cap.tokens.unwrap_or(0) >= 0
                    && cap.micro_usd.unwrap_or(0) >= 0,
                "Invalid daily limit"
            );
        }
        let mut seen = std::collections::HashSet::new();
        for rate in &self.routes {
            ensure!(
                rate.max_tokens > 0
                    && rate.max_micro_usd.unwrap_or(0) >= 0
                    && !rate.model.is_empty()
                    && seen.insert((super::base(&rate.provider)?, &rate.model)),
                "Invalid or duplicate route reservation"
            );
        }
        Ok(())
    }

    fn charge(&self, scope: &Scope, provider: &str, model: &str) -> Result<()> {
        let base = super::base(provider)?;
        let rate = self
            .routes
            .iter()
            .find(|r| r.model == model && super::base(&r.provider).is_ok_and(|u| u == base))
            .context("Administrator budget has no reservation for this route")?;
        let mut db = Connection::open(&self.database)?;
        db.busy_timeout(Duration::from_secs(3))?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch("CREATE TABLE IF NOT EXISTS daily_reservations (day TEXT, scope TEXT, tokens INTEGER NOT NULL, cost INTEGER NOT NULL, PRIMARY KEY(day,scope))")?;
        let day: String = tx.query_row("SELECT date('now')", [], |row| row.get(0))?;
        for (kind, root, cap) in [
            ("profile", &scope.profile, &self.profile),
            ("workspace", &scope.workspace, &self.workspace),
        ] {
            let Some(cap) = cap else { continue };
            let id = format!(
                "{kind}:{}",
                blake3::hash(root.canonicalize()?.as_os_str().as_encoded_bytes()).to_hex()
            );
            let cost = rate.max_micro_usd;
            ensure!(
                cap.micro_usd.is_none() || cost.is_some(),
                "Administrator budget has no price for this route"
            );
            tx.execute(
                "INSERT OR IGNORE INTO daily_reservations VALUES(?1,?2,0,0)",
                params![&day, &id],
            )?;
            let rows=tx.execute("UPDATE daily_reservations SET tokens=tokens+?3,cost=cost+?4 WHERE day=?1 AND scope=?2 AND tokens<=?5-?3 AND cost<=?6-?4",
                params![&day,&id,rate.max_tokens,cost.unwrap_or(0),cap.tokens.unwrap_or(i64::MAX),cap.micro_usd.unwrap_or(i64::MAX)])?;
            ensure!(rows == 1, "Daily {kind} reservation limit reached");
        }
        tx.commit()?;
        Ok(())
    }
}

#[derive(Clone)]
struct Scope {
    profile: PathBuf,
    workspace: PathBuf,
}
tokio::task_local! {static SCOPE:Scope;}

pub fn scope<T, F: Future<Output = T>>(
    profile: &Path,
    workspace: &Path,
    future: F,
) -> impl Future<Output = T> + use<T, F> {
    SCOPE.scope(
        Scope {
            profile: profile.into(),
            workspace: workspace.into(),
        },
        future,
    )
}

pub async fn reserve(provider: &str, model: &str) -> Result<()> {
    let Some(limits) = current()?.rules.budget.as_ref() else {
        return Ok(());
    };
    let scope = SCOPE
        .try_with(Clone::clone)
        .context("An active profile and workspace are required by administrator budget policy")?;
    let (provider, model) = (provider.to_owned(), model.to_owned());
    tokio::task::spawn_blocking(move || limits.charge(&scope, &provider, &model)).await?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn contenders_cannot_both_reserve_the_last_request() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path();
        let scope = Scope {
            profile: path.into(),
            workspace: path.into(),
        };
        let mut limits = Limits {
            database: path.join("counters.sqlite"),
            profile: Some(Cap {
                tokens: Some(10),
                micro_usd: None,
            }),
            workspace: Some(Cap {
                tokens: None,
                micro_usd: Some(30),
            }),
            routes: vec![Rate {
                provider: "https://example.org".into(),
                model: "a".into(),
                max_tokens: 5,
                max_micro_usd: None,
            }],
        };
        limits.validate()?;
        let attempt = |limits: &Limits| limits.charge(&scope, "https://example.org", "a");
        assert!(attempt(&limits).is_err());
        limits.routes[0].max_micro_usd = Some(30);
        let start = std::sync::Barrier::new(2);
        let run = || {
            start.wait();
            attempt(&limits).is_ok()
        };
        std::thread::scope(|s| {
            let first = s.spawn(run);
            let second = run();
            assert_ne!(first.join().unwrap(), second);
        });
        let other = path.join("other");
        std::fs::create_dir(&other)?;
        let another = Scope {
            workspace: other,
            profile: path.into(),
        };
        limits.charge(&another, "https://example.org", "a")?;
        assert!(attempt(&limits).is_err());
        Ok(())
    }
}
