//! An issue's status changes, read from its changelog.

use std::collections::HashSet;

use serde::Deserialize;

use super::worklog::days_in_month;
use super::{ApiError, JiraClient, validate_issue_key};
use crate::api::types::{ChangelogEntry, ChangelogItem, StatusChange};

/// Entries requested per page of the Cloud changelog endpoint, its maximum.
const PAGE_SIZE: usize = 100;

/// A page of `GET issue/{key}/changelog` (Cloud). Jira always sends where the
/// page starts, how many entries exist and whether the page is the last. The
/// walk depends on each, so `required` refuses a page without one.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangelogPage {
    values: Vec<ChangelogEntry>,
    start_at: Option<usize>,
    is_last: Option<bool>,
    total: Option<usize>,
}

/// The `changelog` object of `GET issue/{key}?expand=changelog` (Data Center).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExpandedChangelog {
    histories: Vec<ChangelogEntry>,
    start_at: Option<usize>,
    total: Option<usize>,
}

#[derive(Deserialize)]
struct IssueWithChangelog {
    changelog: Option<ExpandedChangelog>,
}

/// The status moves read so far. Entries are reduced to their moves as they
/// arrive, so the other fields an issue's edits changed, whole descriptions
/// among them, are not held for the length of the walk.
struct History<'a> {
    key: &'a str,
    /// Ids of every entry read, to tell a repeated one.
    seen: HashSet<String>,
    /// Each move with the instant it was made.
    moves: Vec<(i64, StatusChange)>,
}

impl<'a> History<'a> {
    fn new(key: &'a str) -> Self {
        Self {
            key,
            seen: HashSet::new(),
            moves: Vec::new(),
        }
    }

    /// Entries read, repeated ones never among them.
    fn entries(&self) -> usize {
        self.seen.len()
    }

    fn take(&mut self, entries: Vec<ChangelogEntry>) -> Result<(), ApiError> {
        let key = self.key;
        for entry in entries {
            for item in entry.items {
                let moved = is_status_move(&item).ok_or_else(|| {
                    ApiError::Other(format!(
                        "Jira did not say whether the \"status\" change in changelog entry {} of {key} is the workflow status or a custom field, so its status history is unknown",
                        entry.id
                    ))
                })?;
                if !moved {
                    continue;
                }
                let at = instant_millis(&entry.created).ok_or_else(|| {
                    ApiError::Other(format!(
                        "Jira reported the changelog timestamp `{}` for {key}, which cannot be read, so the order of its status history is unknown",
                        entry.created
                    ))
                })?;
                self.moves.push((
                    at,
                    StatusChange {
                        at: entry.created.clone(),
                        author: entry.author.clone(),
                        from: item.from_string,
                        to: item.to_string,
                    },
                ));
            }
            // A repeated entry is a move counted twice, and on Cloud a page
            // that made no progress and would be requested forever.
            if !self.seen.insert(entry.id.clone()) {
                return Err(ApiError::Other(format!(
                    "Jira returned changelog entry {} more than once for {key}, so its status history is unreliable",
                    entry.id
                )));
            }
        }
        Ok(())
    }

    /// The moves by the instant they were made, keeping Jira's order between
    /// moves made at the same instant. Data Center documents no order for an
    /// expanded changelog.
    fn oldest_first(mut self) -> Vec<StatusChange> {
        self.moves.sort_by_key(|(at, _)| *at);
        self.moves.into_iter().map(|(_, change)| change).collect()
    }
}

impl JiraClient {
    /// Every status change of an issue, oldest first.
    ///
    /// A changelog Jira serves only in part, with an entry repeated, with a
    /// status change at an instant that cannot be read, or without saying
    /// which field a "status" change belongs to, is an error: it would
    /// otherwise pass for a complete, ordered history with moves missing,
    /// doubled or misplaced.
    pub async fn status_history(&self, key: &str) -> Result<Vec<StatusChange>, ApiError> {
        validate_issue_key(key)?;
        let mut history = History::new(key);
        if self.api_version >= 3 {
            self.changelog_pages(key, &mut history).await?;
        } else {
            self.expanded_changelog(key, &mut history).await?;
        }
        Ok(history.oldest_first())
    }

    /// Cloud serves the changelog from its own paginated endpoint. `isLast`
    /// ends the walk; the total says whether what was read is everything.
    async fn changelog_pages(&self, key: &str, history: &mut History<'_>) -> Result<(), ApiError> {
        // The largest total any page reported: entries added during the walk
        // raise it, and nothing removes a changelog entry.
        let mut total = 0;
        loop {
            let requested = history.entries();
            let page: ChangelogPage = self
                .get(&format!(
                    "issue/{key}/changelog?startAt={requested}&maxResults={PAGE_SIZE}"
                ))
                .await?;
            require_offset(key, required(key, page.start_at, "startAt")?, requested)?;
            total = total.max(required(key, page.total, "total")?);
            let is_last = required(key, page.is_last, "isLast")?;
            let fetched = page.values.len();
            history.take(page.values)?;

            if is_last {
                return require_total(key, total, history.entries());
            }
            if fetched == 0 {
                return Err(incomplete(
                    key,
                    format!(
                        "Jira returned an empty changelog page after {requested} entries without ending the changelog"
                    ),
                ));
            }
        }
    }

    /// Data Center has no changelog endpoint: the issue read embeds the whole
    /// changelog when asked to expand it.
    async fn expanded_changelog(
        &self,
        key: &str,
        history: &mut History<'_>,
    ) -> Result<(), ApiError> {
        let issue: IssueWithChangelog = self
            .get(&format!("issue/{key}?expand=changelog&fields=status"))
            .await?;
        let changelog = issue.changelog.ok_or_else(|| {
            ApiError::Other(format!(
                "Jira returned no changelog for {key}, so its status history is unknown"
            ))
        })?;
        require_offset(key, required(key, changelog.start_at, "startAt")?, 0)?;
        let total = required(key, changelog.total, "total")?;
        require_total(key, total, changelog.histories.len())?;
        history.take(changelog.histories)
    }
}

fn incomplete(key: &str, reason: String) -> ApiError {
    ApiError::Other(format!(
        "{reason} for {key}, so its status history is incomplete"
    ))
}

/// A paging fact Jira left out is not assumed: each plausible default would
/// let a partial changelog pass for a whole one.
fn required<T>(key: &str, value: Option<T>, name: &str) -> Result<T, ApiError> {
    value.ok_or_else(|| {
        ApiError::Other(format!(
            "Jira's changelog response for {key} has no `{name}`, so its status history cannot be read in full"
        ))
    })
}

/// A page starting anywhere but where it was asked to repeats or skips entries.
fn require_offset(key: &str, start_at: usize, requested: usize) -> Result<(), ApiError> {
    if start_at == requested {
        return Ok(());
    }
    Err(incomplete(
        key,
        format!("Jira returned changelog entries from offset {start_at} instead of {requested}"),
    ))
}

fn require_total(key: &str, total: usize, fetched: usize) -> Result<(), ApiError> {
    if total <= fetched {
        return Ok(());
    }
    Err(incomplete(
        key,
        format!("Jira returned {fetched} of {total} changelog entries"),
    ))
}

/// Milliseconds since the Unix epoch of a timestamp in the one form Jira
/// writes, `2024-01-16T09:00:00.000+0100`. `None` for any other form and for a
/// date, time or offset that does not exist: the order of the history rests on
/// this reading, so nothing is guessed.
fn instant_millis(timestamp: &str) -> Option<i64> {
    const SHAPE: &[u8] = b"dddd-dd-ddTdd:dd:dd.ddd+dddd";
    let bytes = timestamp.as_bytes();
    let matches = |(byte, shape): (&u8, &u8)| match shape {
        b'd' => byte.is_ascii_digit(),
        b'+' => matches!(byte, b'+' | b'-'),
        literal => byte == literal,
    };
    if bytes.len() != SHAPE.len() || !bytes.iter().zip(SHAPE).all(matches) {
        return None;
    }
    // All ASCII from here on, so byte ranges are character ranges.
    let part = |range: std::ops::Range<usize>| timestamp[range].parse::<i64>().ok();
    let (year, month, day) = (part(0..4)?, part(5..7)?, part(8..10)?);
    let (hour, minute, second) = (part(11..13)?, part(14..16)?, part(17..19)?);
    let (offset_hours, offset_minutes) = (part(24..26)?, part(26..28)?);
    if !(1..=12).contains(&month)
        || day < 1
        || day
            > i64::from(days_in_month(
                u32::try_from(year).ok()?,
                u32::try_from(month).ok()?,
            ))
        || hour > 23
        || minute > 59
        || second > 59
        || offset_hours > 14
        || offset_minutes > 59
    {
        return None;
    }
    let local = days_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second;
    let offset = offset_hours * 3600 + offset_minutes * 60;
    let offset = if bytes[23] == b'-' { -offset } else { offset };
    Some((local - offset) * 1000 + part(20..23)?)
}

/// Days from 1970-01-01 to a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Whether a changelog item is a move of the workflow status. A custom field
/// may also be named "status", so the name alone decides nothing: the field id
/// does where Jira sends one (Cloud), and otherwise the field type (Data
/// Center). `None` when Jira sent neither in a form that tells.
fn is_status_move(item: &ChangelogItem) -> Option<bool> {
    if let Some(id) = item.field_id.as_deref().filter(|id| !id.trim().is_empty()) {
        return Some(id == "status");
    }
    if item.field != "status" {
        return Some(false);
    }
    match item.fieldtype.as_deref() {
        Some("jira") => Some(true),
        Some("custom") => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instant_millis_reads_jira_timestamps() {
        assert_eq!(instant_millis("1970-01-01T00:00:00.000+0000"), Some(0));
        assert_eq!(
            instant_millis("2024-01-16T09:00:00.000+0000"),
            Some(1_705_395_600_000)
        );
        assert_eq!(
            instant_millis("2024-01-16T10:00:00.250+0100"),
            Some(1_705_395_600_250)
        );
        assert_eq!(
            instant_millis("2024-01-16T03:30:00.000-0530"),
            Some(1_705_395_600_000)
        );
        // A leap day, and the day after a non-leap February.
        assert_eq!(
            instant_millis("2024-02-29T00:00:00.000+0000"),
            Some(1_709_164_800_000)
        );
        assert_eq!(
            instant_millis("2023-03-01T00:00:00.000+0000"),
            Some(1_677_628_800_000)
        );
    }

    #[test]
    fn instant_millis_orders_by_instant_not_by_wall_clock() {
        let earlier = instant_millis("2024-01-16T12:00:00.000+0500").unwrap();
        let later = instant_millis("2024-01-16T09:00:00.000+0000").unwrap();
        assert!(earlier < later);
    }

    #[test]
    fn instant_millis_refuses_every_other_form() {
        for timestamp in [
            "",
            "yesterday",
            "2024-01-16",
            // Other spellings of a real instant: a zone letter, a colon in the
            // offset, no fraction, a longer fraction, no zone.
            "2024-01-16T09:00:00.000Z",
            "2024-01-16T09:00:00.000z",
            "2024-01-16T09:00:00.000+01:00",
            "2024-01-16T09:00:00+0100",
            "2024-01-16T09:00:00.123456+0100",
            "2024-01-16T09:00:00.000",
            "2024-01-16 09:00:00.000+0100",
            // Dates, times and offsets that do not exist.
            "2023-02-29T10:00:00.000+0000",
            "2024-04-31T10:00:00.000+0000",
            "2024-13-16T09:00:00.000+0000",
            "2024-01-00T09:00:00.000+0000",
            "2024-01-16T24:00:00.000+0000",
            "2024-01-16T09:60:00.000+0000",
            "2024-01-16T09:00:60.000+0000",
            "2024-01-16T09:00:00.000+9969",
            "2024-01-16T09:00:00.000+0060",
            // As long as the real form, but not ASCII digits.
            "2024-01-16T09:00:00.000+1\u{e9}1",
            "2024-01-16T09:00:00.000Z0100",
        ] {
            assert_eq!(instant_millis(timestamp), None, "{timestamp}");
        }
    }

    fn item(field: &str, field_id: Option<&str>, fieldtype: Option<&str>) -> ChangelogItem {
        ChangelogItem {
            field: field.into(),
            field_id: field_id.map(Into::into),
            fieldtype: fieldtype.map(Into::into),
            from_string: None,
            to_string: None,
        }
    }

    #[test]
    fn a_status_move_is_told_by_field_id_then_by_field_type() {
        // Cloud sends the id; it decides, whatever the display name says.
        assert_eq!(
            is_status_move(&item("status", Some("status"), None)),
            Some(true)
        );
        assert_eq!(
            is_status_move(&item("Status", Some("status"), Some("jira"))),
            Some(true)
        );
        assert_eq!(
            is_status_move(&item("status", Some("customfield_10001"), Some("custom"))),
            Some(false)
        );
        assert_eq!(
            is_status_move(&item("resolution", Some("resolution"), None)),
            Some(false)
        );
        // Data Center sends only the type.
        assert_eq!(
            is_status_move(&item("status", None, Some("jira"))),
            Some(true)
        );
        assert_eq!(
            is_status_move(&item("status", None, Some("custom"))),
            Some(false)
        );
        assert_eq!(is_status_move(&item("assignee", None, None)), Some(false));
        // A blank id is no id.
        assert_eq!(
            is_status_move(&item("status", Some(""), Some("jira"))),
            Some(true)
        );
        // Named "status" with nothing to tell which field it is.
        assert_eq!(is_status_move(&item("status", None, None)), None);
        assert_eq!(is_status_move(&item("status", Some(" "), None)), None);
        assert_eq!(is_status_move(&item("status", None, Some(""))), None);
        assert_eq!(is_status_move(&item("status", None, Some("other"))), None);
    }
}
