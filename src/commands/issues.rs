mod bulk;
mod create_meta;
pub use create_meta::create_meta;
mod transitions;
pub use bulk::{bulk_assign, bulk_transition, delete_issues};

use std::path::{Path, PathBuf};

use owo_colors::OwoColorize;

use crate::api::{
    ApiError, Attachment, Issue, IssueDraft, IssueLink, IssueUpdate, JiraClient, TransitionInput,
    UserField, Version, escape_jql,
};
use crate::output::{OutputConfig, use_color};

/// Filter set shared by `issues list` and `issues mine`.
///
/// Each `Option<&str>` field maps to one CLI flag and emits one JQL clause when set.
/// `components`, `labels`, and `fix_versions` are slices because the CLI accepts those flags repeatably.
#[derive(Default)]
pub struct ListFilters<'a> {
    pub project: Option<&'a str>,
    pub status: Option<&'a str>,
    pub assignee: Option<&'a str>,
    pub issue_type: Option<&'a str>,
    pub sprint: Option<&'a str>,
    pub components: Option<&'a [&'a str]>,
    pub labels: Option<&'a [&'a str]>,
    pub fix_versions: Option<&'a [&'a str]>,
    pub jql_extra: Option<&'a str>,
}

pub async fn list(
    client: &JiraClient,
    out: &OutputConfig,
    filters: ListFilters<'_>,
    limit: usize,
    offset: usize,
    all: bool,
    fields: Option<&[String]>,
) -> Result<(), ApiError> {
    let jql = build_list_jql(&filters);
    enable_lookups_for(client, out, fields).await?;
    if all {
        let issues = client.search_all(&jql).await?;
        let n = issues.len();
        render_results(
            out,
            &issues,
            PageInfo {
                total: Some(n),
                start_at: 0,
                max_results: n,
                more: false,
            },
            client,
            fields,
        );
    } else {
        let resp = client.search(&jql, limit, offset).await?;
        let more = !resp.is_last;
        render_results(
            out,
            &resp.issues,
            PageInfo {
                total: resp.total,
                start_at: resp.start_at,
                max_results: resp.max_results,
                more,
            },
            client,
            fields,
        );
    }
    Ok(())
}

/// List issues assigned to the current user.
pub async fn mine(
    client: &JiraClient,
    out: &OutputConfig,
    mut filters: ListFilters<'_>,
    limit: usize,
    all: bool,
    fields: Option<&[String]>,
) -> Result<(), ApiError> {
    filters.assignee = Some("me");
    list(client, out, filters, limit, 0, all, fields).await
}

/// List comments on an issue.
pub async fn comments(client: &JiraClient, out: &OutputConfig, key: &str) -> Result<(), ApiError> {
    let issue = client.get_issue(key).await?;
    let comment_list = issue.fields.comment.as_ref();

    if out.json {
        let comments_json: Vec<serde_json::Value> = comment_list
            .map(|cl| {
                cl.comments
                    .iter()
                    .map(|c| {
                        serde_json::json!({
                            "id": c.id,
                            "author": user_to_json(Some(&c.author)),
                            "body": c.body_text(),
                            "created": c.created,
                            "updated": c.updated,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let total = comment_list.map(|cl| cl.total).unwrap_or(0);
        out.print_data(
            &serde_json::to_string_pretty(&serde_json::json!({
                "issue": key,
                "total": total,
                "comments": comments_json,
            }))
            .expect("failed to serialize JSON"),
        );
    } else {
        match comment_list {
            None => {
                out.print_message(&format!("No comments on {key}."));
            }
            Some(cl) if cl.comments.is_empty() => {
                out.print_message(&format!("No comments on {key}."));
            }
            Some(cl) => {
                let color = use_color();
                out.print_message(&format!("Comments on {key} ({}):", cl.total));
                for c in &cl.comments {
                    println!();
                    let author = if color {
                        c.author.display_name.bold().to_string()
                    } else {
                        c.author.display_name.clone()
                    };
                    println!("  {} - {}", author, format_date(&c.created));
                    let body = display_text(c.body.as_ref(), 4, color);
                    for line in body.lines() {
                        println!("    {line}");
                    }
                }
            }
        }
    }
    Ok(())
}

/// List an issue's status changes, oldest first.
pub async fn history(client: &JiraClient, out: &OutputConfig, key: &str) -> Result<(), ApiError> {
    let changes = client.status_history(key).await?;

    if out.json {
        let changes_json: Vec<serde_json::Value> = changes
            .iter()
            .map(|c| {
                serde_json::json!({
                    "at": c.at,
                    "author": user_to_json(c.author.as_ref()),
                    "from": c.from,
                    "to": c.to,
                })
            })
            .collect();
        out.print_data(
            &serde_json::to_string_pretty(&serde_json::json!({
                "issue": key,
                "total": changes.len(),
                "changes": changes_json,
            }))
            .expect("failed to serialize JSON"),
        );
    } else if changes.is_empty() {
        out.print_message(&format!("No status changes on {key}."));
    } else {
        out.print_message(&format!("Status changes on {key} ({}):", changes.len()));
        let when: Vec<String> = changes.iter().map(|c| format_instant(&c.at)).collect();
        let moves: Vec<String> = changes
            .iter()
            .map(|c| {
                format!(
                    "{} -> {}",
                    c.from.as_deref().unwrap_or("-"),
                    c.to.as_deref().unwrap_or("-")
                )
            })
            .collect();
        let when_w = when.iter().map(|w| w.chars().count()).max().unwrap_or(0);
        let moves_w = moves.iter().map(|m| m.chars().count()).max().unwrap_or(0);
        for ((when, moved), change) in when.iter().zip(&moves).zip(&changes) {
            let author = change
                .author
                .as_ref()
                .map_or("-", |a| a.display_name.as_str());
            println!("  {when:<when_w$}  {moved:<moves_w$}  {author}");
        }
    }
    Ok(())
}

struct PageInfo {
    total: Option<usize>,
    start_at: usize,
    max_results: usize,
    more: bool,
}

fn render_results(
    out: &OutputConfig,
    issues: &[Issue],
    page: PageInfo,
    client: &JiraClient,
    fields: Option<&[String]>,
) {
    if out.json {
        let total_json: serde_json::Value = match page.total {
            Some(n) => serde_json::json!(n),
            None => serde_json::Value::Null,
        };
        let items: Vec<serde_json::Value> = issues
            .iter()
            .map(|i| filter_fields(issue_to_json(i, client), fields))
            .collect();
        out.print_data(
            &serde_json::to_string_pretty(&serde_json::json!({
                "items": items,
                "total": total_json,
                "startAt": page.start_at,
                "maxResults": page.max_results,
            }))
            .expect("failed to serialize JSON"),
        );
    } else {
        render_issue_table(issues, out);
        if page.more {
            match page.total {
                Some(n) => out.print_message(&format!(
                    "Showing {}-{} of {} issues - use --limit/--offset or --all to paginate",
                    page.start_at + 1,
                    page.start_at + issues.len(),
                    n
                )),
                None => out.print_message(&format!(
                    "Showing {}-{} issues (more available) - use --limit/--offset or --all to paginate",
                    page.start_at + 1,
                    page.start_at + issues.len()
                )),
            }
        } else {
            out.print_message(&format!("{} issues", issues.len()));
        }
    }
}

/// Turn on the derived-value lookups a listing reports, and only those: the
/// table shows story points but never the epic.
///
/// Story points that were asked for by name must be there: a site without a
/// story points field, or a failed field discovery, is then an error, since
/// every item would otherwise come back as an empty object that reads like the
/// issues are unestimated. Otherwise they are an extra the listing does without,
/// saying why on stderr when discovery failed.
pub(crate) async fn enable_lookups_for(
    client: &JiraClient,
    out: &OutputConfig,
    fields: Option<&[String]>,
) -> Result<(), ApiError> {
    let requested = |name: &str| fields.is_none_or(|names| names.iter().any(|n| n == name));
    if out.json && requested("epic") {
        client.enable_epic_lookup();
    }
    if out.json && !requested("storyPoints") {
        return Ok(());
    }
    // `--fields` filters JSON only; reaching here with JSON output and a
    // field list means that list names storyPoints.
    let explicit = out.json && fields.is_some();
    match client.story_point_fields().await {
        Ok(found) if found.is_empty() && explicit => Err(ApiError::InvalidInput(
            "--fields storyPoints: this site has no story points field (no Jira Software \
             estimate field and no number field named \"Story Points\"). If it estimates \
             with another field, set story_points_field in the profile or \
             JIRA_STORY_POINTS_FIELD"
                .into(),
        )),
        Ok(_) => {
            client.enable_story_points_lookup();
            Ok(())
        }
        Err(error) if explicit => Err(error),
        Err(error) => {
            out.print_message(&format!(
                "Warning: story point data unavailable: field discovery failed: {error}"
            ));
            Ok(())
        }
    }
}

/// Parse a comma-separated `--fields` argument, refusing names that are not
/// keys of the issue JSON. An unknown name must fail rather than quietly
/// filter every item down to an object that looks like the field is empty.
pub fn parse_fields_arg(arg: &str) -> Result<Vec<String>, ApiError> {
    let names: Vec<String> = arg
        .split(',')
        .map(|f| f.trim().to_owned())
        .filter(|f| !f.is_empty())
        .collect();
    if names.is_empty() {
        return Err(ApiError::InvalidInput(format!(
            "--fields needs at least one name. Valid names: {}",
            ISSUE_SUMMARY_KEYS.join(", ")
        )));
    }
    let unknown: Vec<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|name| !ISSUE_SUMMARY_KEYS.contains(name))
        .collect();
    if !unknown.is_empty() {
        return Err(ApiError::InvalidInput(format!(
            "Unknown --fields name(s): {}. Valid names: {}",
            unknown.join(", "),
            ISSUE_SUMMARY_KEYS.join(", ")
        )));
    }
    Ok(names)
}

/// Retain only the requested fields from a JSON object. When `fields` is `None`
/// or empty, the original value is returned unchanged.
pub fn filter_fields(mut value: serde_json::Value, fields: Option<&[String]>) -> serde_json::Value {
    let Some(names) = fields else { return value };
    if names.is_empty() {
        return value;
    }
    if let Some(obj) = value.as_object_mut() {
        obj.retain(|k, _| names.iter().any(|f| f == k));
    }
    value
}

pub async fn show(
    client: &JiraClient,
    out: &OutputConfig,
    key: &str,
    open: bool,
) -> Result<(), ApiError> {
    client.enable_epic_lookup();
    client.enable_story_points_lookup();
    let (issue, warning) = client.get_issue_with_sprints_diagnostic(key).await?;

    if open {
        open_in_browser(&client.browse_url(&issue.key));
    }

    if out.json {
        let mut detail = issue_detail_to_json(&issue, client);
        if let Some(ref warning) = warning {
            detail["warnings"] = serde_json::json!([warning]);
        }
        out.print_data(&serde_json::to_string_pretty(&detail).expect("failed to serialize JSON"));
    } else {
        render_issue_detail(&issue);
        if let Some(warning) = warning {
            eprintln!("Warning: {warning}");
        }
    }
    Ok(())
}

pub async fn create(
    client: &JiraClient,
    out: &OutputConfig,
    draft: &IssueDraft<'_>,
    sprint: Option<&str>,
    board: Option<u64>,
    custom_fields: &[(String, serde_json::Value)],
    dry_run: bool,
) -> Result<(), ApiError> {
    let project = custom_fields
        .iter()
        .rev()
        .find(|(key, _)| key == "project")
        .and_then(|(_, value)| value["key"].as_str().or_else(|| value["id"].as_str()))
        .unwrap_or(draft.project_key);
    let resolved_sprint = match sprint {
        Some(s) => {
            let resolved = client
                .resolve_sprint_scoped(s, Some(project), board)
                .await?;
            validate_writable_sprint(&resolved)?;
            Some(resolved)
        }
        None if board.is_some() => {
            return Err(ApiError::InvalidInput("--board requires --sprint".into()));
        }
        None => None,
    };
    if dry_run {
        let prepared = client.preview_create_issue(draft, custom_fields).await?;
        print_write_preview(
            out,
            "create",
            None,
            prepared,
            resolved_sprint.as_ref(),
            true,
        );
        return Ok(());
    }
    let resp = client.create_issue(draft, custom_fields).await?;
    let url = client.browse_url(&resp.key);

    let mut result = serde_json::json!({ "key": resp.key, "id": resp.id, "url": url });
    if let Some(p) = draft.parent {
        result["parent"] = serde_json::json!(p);
    }
    if let Some(epic) = draft.epic {
        result["epic"] = serde_json::json!(epic);
    }
    if let Some(resolved) = resolved_sprint {
        client
            .move_issue_to_sprint(&resp.key, resolved.id)
            .await
            .map_err(|source| ApiError::PartialSuccess {
                key: resp.key.clone(),
                url: url.clone(),
                sprint_id: resolved.id,
                created: true,
                source: Box::new(source),
            })?;
        result["sprintId"] = serde_json::json!(resolved.id);
        result["sprintName"] = serde_json::json!(resolved.name);
    }
    out.print_result(&result, &resp.key);
    Ok(())
}

pub async fn update(
    client: &JiraClient,
    out: &OutputConfig,
    key: &str,
    update: &IssueUpdate<'_>,
    sprint: Option<(&str, Option<u64>)>,
    custom_fields: &[(String, serde_json::Value)],
    dry_run: bool,
) -> Result<(), ApiError> {
    let has_fields = update.summary.is_some()
        || update.description.is_some()
        || update.priority.is_some()
        || update.issue_type.is_some()
        || update.epic.is_some()
        || update.clear_epic
        || update.components.is_some()
        || update.fix_versions.is_some()
        || update.labels.is_some()
        || update.assignee.is_some()
        || !custom_fields.is_empty();
    if !has_fields && sprint.is_none() {
        return Err(ApiError::InvalidInput(
            "At least one field or --sprint is required".into(),
        ));
    }
    let resolved_sprint = match sprint {
        Some((specifier, board)) => {
            Some(resolve_issue_sprint(client, key, specifier, board).await?)
        }
        None => None,
    };
    if has_fields && resolved_sprint.is_some() {
        client.preflight_sprint_move_permission(key).await?;
    }
    if dry_run {
        if !has_fields && resolved_sprint.is_some() {
            client.issue_project(key).await?;
        }
        let prepared = if has_fields {
            client
                .preview_update_issue(key, update, custom_fields)
                .await?
        } else {
            serde_json::json!({"fields":null,"metadata":{"issueTypes":null,"fields":null},"warnings":[]})
        };
        print_write_preview(
            out,
            "update",
            Some(key),
            prepared,
            resolved_sprint.as_ref(),
            has_fields,
        );
        return Ok(());
    }
    if has_fields {
        client.update_issue(key, update, custom_fields).await?;
    }
    if let Some(resolved) = resolved_sprint {
        let result = client.move_issue_to_sprint(key, resolved.id).await;
        if has_fields {
            result.map_err(|source| ApiError::PartialSuccess {
                key: key.to_owned(),
                url: client.browse_url(key),
                sprint_id: resolved.id,
                created: false,
                source: Box::new(source),
            })?;
        } else {
            result?;
        }
        out.print_result(
            &serde_json::json!({"key":key,"updated":true,"sprintId":resolved.id,"sprintName":resolved.name}),
            &format!("Moved {key} to {} ({})", resolved.name, resolved.id),
        );
    } else {
        out.print_result(
            &serde_json::json!({ "key": key, "updated": true }),
            &format!("Updated {key}"),
        );
    }
    Ok(())
}

/// Move an issue to a sprint.
pub async fn move_to_sprint(
    client: &JiraClient,
    out: &OutputConfig,
    key: &str,
    sprint: &str,
    board: Option<u64>,
    dry_run: bool,
) -> Result<(), ApiError> {
    let resolved = resolve_issue_sprint(client, key, sprint, board).await?;
    if dry_run {
        if board.is_some() || sprint.trim().parse::<u64>().is_ok() {
            client.issue_project(key).await?;
        }
        let prepared = serde_json::json!({"fields":null, "metadata":{"issueTypes":null,"fields":null},
            "warnings":["Jira may apply additional permission or workflow validators when the move is submitted."]});
        print_write_preview(out, "move", Some(key), prepared, Some(&resolved), false);
        return Ok(());
    }
    client.move_issue_to_sprint(key, resolved.id).await?;
    out.print_result(
        &serde_json::json!({
            "issue": key,
            "sprintId": resolved.id,
            "sprintName": resolved.name,
        }),
        &format!("Moved {key} to {} ({})", resolved.name, resolved.id),
    );
    Ok(())
}

async fn resolve_issue_sprint(
    client: &JiraClient,
    key: &str,
    sprint: &str,
    board: Option<u64>,
) -> Result<crate::api::Sprint, ApiError> {
    // Also confirms that a preview targets an existing issue when the sprint
    // is supplied by ID or explicitly scoped to a board.
    let project = if board.is_none() && sprint.trim().parse::<u64>().is_err() {
        Some(client.issue_project(key).await?)
    } else {
        None
    };
    let resolved = client
        .resolve_sprint_scoped(sprint, project.as_deref(), board)
        .await?;
    validate_writable_sprint(&resolved)?;
    Ok(resolved)
}

fn print_write_preview(
    out: &OutputConfig,
    operation: &str,
    key: Option<&str>,
    mut prepared: serde_json::Value,
    sprint: Option<&crate::api::Sprint>,
    field_write: bool,
) {
    prepared["dryRun"] = serde_json::json!(true);
    prepared["operation"] = serde_json::json!(operation);
    prepared["key"] = serde_json::json!(key);
    prepared["sprint"] = serde_json::json!(
        sprint.map(|s| serde_json::json!({"id":s.id,"name":s.name,"state":s.state}))
    );
    let mut steps = match operation {
        "create" => vec!["create_issue"],
        "update" if field_write => vec!["update_issue"],
        _ => vec![],
    };
    if sprint.is_some() {
        steps.push("move_to_sprint");
    }
    prepared["steps"] = serde_json::json!(steps);
    // Text previews retain the exact normalized fields, too.
    out.print_result(
        &prepared,
        &format!(
            "Dry run: no changes made.\n{}",
            serde_json::to_string_pretty(&prepared).expect("preview JSON")
        ),
    );
}

fn validate_writable_sprint(sprint: &crate::api::Sprint) -> Result<(), ApiError> {
    if sprint.state != "active" && sprint.state != "future" {
        return Err(ApiError::InvalidInput(format!(
            "Sprint {} ({:?}) is {}; choose an active or future sprint",
            sprint.id, sprint.name, sprint.state
        )));
    }
    Ok(())
}

/// Print a `--dry-run` result: the JSON preview with `dryRun: true`, or the
/// summary followed by any warnings.
fn print_dry_run(out: &OutputConfig, mut preview: serde_json::Value, summary: &str) {
    preview["dryRun"] = serde_json::json!(true);
    let mut text = format!("Dry run: no changes made.\n{summary}");
    for warning in preview["warnings"].as_array().into_iter().flatten() {
        if let Some(warning) = warning.as_str() {
            text.push_str(&format!("\nWarning: {warning}"));
        }
    }
    out.print_result(&preview, &text);
}

/// Report preflight warnings on stderr before a write proceeds.
pub(super) fn warn_all(warnings: &[String]) {
    for warning in warnings {
        eprintln!("Warning: {warning}");
    }
}

pub async fn comment(
    client: &JiraClient,
    out: &OutputConfig,
    key: &str,
    body: &str,
    dry_run: bool,
) -> Result<(), ApiError> {
    if dry_run {
        let warnings = client.preview_comment(key, body).await?;
        print_dry_run(
            out,
            serde_json::json!({"operation": "comment", "key": key, "body": body, "warnings": warnings}),
            &format!("Would comment on {key}:\n{body}"),
        );
        return Ok(());
    }
    let c = client.add_comment(key, body).await?;
    let url = client.browse_url(key);
    out.print_result(
        &serde_json::json!({
            "id": c.id,
            "issue": key,
            "url": url,
            "author": c.author.display_name,
            "created": c.created,
        }),
        &format!("Comment added to {key}"),
    );
    Ok(())
}

pub async fn transition(
    client: &JiraClient,
    out: &OutputConfig,
    key: &str,
    to: &str,
    input: &TransitionInput<'_>,
    dry_run: bool,
) -> Result<(), ApiError> {
    let available = client.get_transitions(key).await?;
    let selected = transitions::resolve(key, to, &available)?;
    let prepared = client.prepare_transition(key, selected, input).await?;
    let status = selected
        .to
        .as_ref()
        .map_or(selected.name.as_str(), |s| s.name.as_str());
    if dry_run {
        print_dry_run(
            out,
            serde_json::json!({
                "operation": "transition",
                "key": key,
                "transition": {"id": selected.id, "name": selected.name},
                "status": status,
                "fields": prepared.fields,
                "comment": input.comment,
                "warnings": prepared.warnings,
            }),
            &format!("Would transition {key} to {status} via {:?}", selected.name),
        );
        return Ok(());
    }
    warn_all(&prepared.warnings);
    let comment = client.transition_issue(key, &prepared).await?;
    out.print_result(
        &serde_json::json!({
            "issue": key,
            "transition": selected.name,
            "status": status,
            "id": selected.id,
            "fields": prepared.fields,
            "commentId": comment.map(|c| c.id),
        }),
        &format!("Transitioned {key} to {status}"),
    );
    Ok(())
}

pub async fn list_transitions(
    client: &JiraClient,
    out: &OutputConfig,
    key: &str,
) -> Result<(), ApiError> {
    let described = client
        .get_transitions(key)
        .await?
        .iter()
        .map(transitions::describe)
        .collect::<Vec<_>>();
    if out.json {
        out.print_data(
            &serde_json::to_string_pretty(&described).expect("failed to serialize JSON"),
        );
    } else {
        transitions::print(&described, use_color());
    }
    Ok(())
}

pub async fn assign(
    client: &JiraClient,
    out: &OutputConfig,
    key: &str,
    assignee: &str,
    dry_run: bool,
) -> Result<(), ApiError> {
    let account_id = resolve_assignee_arg(client, Some(assignee))
        .await?
        .flatten();
    if dry_run {
        let (current, warnings) = client.preview_assign(key, account_id.as_deref()).await?;
        let target = account_id.as_deref().unwrap_or("nobody");
        print_dry_run(
            out,
            serde_json::json!({
                "operation": "assign",
                "key": key,
                "accountId": account_id,
                "currentAssignee": current,
                "warnings": warnings,
            }),
            &format!("Would assign {key} to {target}"),
        );
        return Ok(());
    }
    let Some(account_id) = account_id else {
        client.assign_issue(key, None).await?;
        out.print_result(
            // Both paths emit the same keys. A null `accountId` is the unassigned
            // state; a separate `assignee` key here would make the shape of the
            // response depend on which path ran.
            &serde_json::json!({ "issue": key, "accountId": null }),
            &format!("Unassigned {key}"),
        );
        return Ok(());
    };

    client.assign_issue(key, Some(&account_id)).await?;
    out.print_result(
        &serde_json::json!({ "issue": key, "accountId": account_id }),
        &format!("Assigned {key} to {assignee}"),
    );
    Ok(())
}

/// List available issue link types.
pub async fn link_types(client: &JiraClient, out: &OutputConfig) -> Result<(), ApiError> {
    let types = client.get_link_types().await?;

    if out.json {
        out.print_data(
            &serde_json::to_string_pretty(&serde_json::json!(
                types
                    .iter()
                    .map(|t| serde_json::json!({
                        "id": t.id,
                        "name": t.name,
                        "inward": t.inward,
                        "outward": t.outward,
                    }))
                    .collect::<Vec<_>>()
            ))
            .expect("failed to serialize JSON"),
        );
        return Ok(());
    }

    for t in &types {
        println!(
            "{:<20}  outward: {}  /  inward: {}",
            t.name, t.outward, t.inward
        );
    }
    Ok(())
}

/// Link two issues.
pub async fn link(
    client: &JiraClient,
    out: &OutputConfig,
    from_key: &str,
    to_key: &str,
    link_type: &str,
    dry_run: bool,
) -> Result<(), ApiError> {
    if dry_run {
        let (link_type, warnings) = client.preview_link(from_key, to_key, link_type).await?;
        let description = format!("{from_key} {} {to_key}", link_type.outward);
        print_dry_run(
            out,
            serde_json::json!({
                "operation": "link",
                "from": from_key,
                "to": to_key,
                "type": {
                    "id": link_type.id,
                    "name": link_type.name,
                    "inward": link_type.inward,
                    "outward": link_type.outward,
                },
                "description": description,
                "warnings": warnings,
            }),
            &format!("Would link: {description} ({})", link_type.name),
        );
        return Ok(());
    }
    let link_type = client.resolve_link_type(link_type).await?;
    client
        .link_issues(from_key, to_key, &link_type.name)
        .await?;
    out.print_result(
        &serde_json::json!({
            "from": from_key,
            "to": to_key,
            "type": link_type.name,
        }),
        &format!(
            "Linked: {from_key} {} {to_key} ({})",
            link_type.outward, link_type.name
        ),
    );
    Ok(())
}

/// Remove an issue link by link ID.
pub async fn unlink(
    client: &JiraClient,
    out: &OutputConfig,
    link_id: &str,
    dry_run: bool,
) -> Result<(), ApiError> {
    if dry_run {
        let (link, warnings) = client.preview_unlink(link_id).await?;
        let inward = link["inwardIssue"]["key"].as_str().unwrap_or("?");
        let outward = link["outwardIssue"]["key"].as_str().unwrap_or("?");
        let phrase = link["type"]["outward"].as_str().unwrap_or("is linked to");
        let description = format!("{inward} {phrase} {outward}");
        print_dry_run(
            out,
            serde_json::json!({
                "operation": "unlink",
                "linkId": link_id,
                "type": link["type"]["name"],
                "inwardIssue": link["inwardIssue"]["key"],
                "outwardIssue": link["outwardIssue"]["key"],
                "description": description,
                "warnings": warnings,
            }),
            &format!("Would remove link {link_id}: {description}"),
        );
        return Ok(());
    }
    client.unlink_issues(link_id).await?;
    out.print_result(
        &serde_json::json!({ "linkId": link_id }),
        &format!("Removed link {link_id}"),
    );
    Ok(())
}

/// Log work (time) on an issue.
pub async fn log_work(
    client: &JiraClient,
    out: &OutputConfig,
    key: &str,
    time_spent: &str,
    comment: Option<&str>,
    started: Option<&str>,
    dry_run: bool,
) -> Result<(), ApiError> {
    if dry_run {
        let (time_spent, started) = crate::api::client::worklog_input(time_spent, started)?;
        let warnings = client.preview_worklog(key).await?;
        print_dry_run(
            out,
            serde_json::json!({
                "operation": "log-work",
                "key": key,
                "timeSpent": time_spent,
                "started": started,
                "comment": comment,
                "warnings": warnings,
            }),
            &format!("Would log {time_spent} on {key}"),
        );
        return Ok(());
    }
    let entry = client.log_work(key, time_spent, comment, started).await?;
    out.print_result(
        &serde_json::json!({
            "id": entry.id,
            "issue": key,
            "timeSpent": entry.time_spent,
            "timeSpentSeconds": entry.time_spent_seconds,
            "author": entry.author.display_name,
            "started": entry.started,
            "created": entry.created,
        }),
        &format!("Logged {} on {key}", entry.time_spent),
    );
    Ok(())
}

/// List the attachments on an issue.
pub async fn attachments(
    client: &JiraClient,
    out: &OutputConfig,
    key: &str,
) -> Result<(), ApiError> {
    let attachments = client.list_attachments(key).await?;

    if out.json {
        out.print_data(
            &serde_json::to_string_pretty(&serde_json::json!({
                "issue": key,
                "total": attachments.len(),
                "attachments": attachments.iter().map(attachment_to_json).collect::<Vec<_>>(),
            }))
            .expect("failed to serialize JSON"),
        );
        return Ok(());
    }

    if attachments.is_empty() {
        out.print_message(&format!("No attachments on {key}."));
        return Ok(());
    }

    let color = use_color();
    let sizes: Vec<String> = attachments.iter().map(|a| format_size(a.size)).collect();
    let id_w = col_width("ID", attachments.iter().map(|a| a.id.len()));
    let name_w = col_width("Filename", attachments.iter().map(|a| a.filename.len()));
    let size_w = col_width("Size", sizes.iter().map(String::len));
    let type_w = col_width("Type", attachments.iter().map(|a| a.mime_type().len()));
    let author_w = col_width("Author", attachments.iter().map(|a| a.author().len()));

    let header = format!(
        "{:<id_w$} {:<name_w$} {:<size_w$} {:<type_w$} {:<author_w$} {}",
        "ID", "Filename", "Size", "Type", "Author", "Created"
    );
    if color {
        println!("{}", header.bold());
    } else {
        println!("{header}");
    }

    for (a, size) in attachments.iter().zip(&sizes) {
        let id = if color {
            format!("{:<id_w$}", a.id).yellow().to_string()
        } else {
            format!("{:<id_w$}", a.id)
        };
        println!(
            "{id} {:<name_w$} {:<size_w$} {:<type_w$} {:<author_w$} {}",
            a.filename,
            size,
            a.mime_type(),
            a.author(),
            format_date(&a.created),
        );
    }
    out.print_message(&format!("{} attachments", attachments.len()));
    Ok(())
}

/// Upload one or more local files to an issue.
pub async fn attach(
    client: &JiraClient,
    out: &OutputConfig,
    key: &str,
    files: &[PathBuf],
    dry_run: bool,
) -> Result<(), ApiError> {
    if dry_run {
        let (files, warnings) = client.preview_attachments(key, files).await?;
        let names: Vec<&str> = files.iter().map(|f| f.filename.as_str()).collect();
        print_dry_run(
            out,
            serde_json::json!({
                "operation": "attach",
                "key": key,
                "files": files.iter().map(|f| serde_json::json!({
                    "filename": f.filename, "size": f.data.len(), "mimeType": f.mime_type,
                })).collect::<Vec<_>>(),
                "warnings": warnings,
            }),
            &format!("Would attach {} to {key}", names.join(", ")),
        );
        return Ok(());
    }
    let uploaded = client.upload_attachments(key, files).await?;
    let names: Vec<&str> = uploaded.iter().map(|a| a.filename.as_str()).collect();
    out.print_result(
        &serde_json::json!({
            "issue": key,
            "attachments": uploaded.iter().map(attachment_to_json).collect::<Vec<_>>(),
        }),
        &format!("Attached {} to {key}", names.join(", ")),
    );
    Ok(())
}

/// Download an attachment into `dir`, using the filename Jira reports for it.
///
/// The directory is created and the target checked for an existing file before
/// any content is fetched, so a refusal never happens after the download.
pub async fn download_attachment(
    client: &JiraClient,
    out: &OutputConfig,
    id: &str,
    dir: &Path,
    force: bool,
) -> Result<(), ApiError> {
    let attachment = client.get_attachment(id).await?;
    let file_name = safe_file_name(&attachment.filename).ok_or_else(|| {
        ApiError::Other(format!(
            "Attachment {id} has an unusable filename '{}'",
            attachment.filename
        ))
    })?;

    std::fs::create_dir_all(dir)
        .map_err(|e| ApiError::Other(format!("cannot create {}: {e}", dir.display())))?;

    let path = dir.join(file_name);
    if !force && path.exists() {
        return Err(ApiError::Conflict(format!(
            "{} already exists. Pass --force to overwrite.",
            path.display()
        )));
    }

    let data = client.download_attachment(id).await?;
    std::fs::write(&path, &data)
        .map_err(|e| ApiError::Other(format!("cannot write {}: {e}", path.display())))?;

    out.print_result(
        &serde_json::json!({
            "id": attachment.id,
            "filename": file_name,
            "path": path.display().to_string(),
            "size": data.len(),
        }),
        &format!("Downloaded {file_name} to {}", path.display()),
    );
    Ok(())
}

/// Delete an attachment by its ID.
pub async fn delete_attachment(
    client: &JiraClient,
    out: &OutputConfig,
    id: &str,
    dry_run: bool,
    consent: crate::confirm::Consent,
) -> Result<(), ApiError> {
    if consent == crate::confirm::Consent::Ask {
        let a = client.get_attachment(id).await?;
        consent.confirm(&format!(
            "Permanently delete attachment {id}: {} ({}, by {})? It cannot be restored.",
            a.filename,
            format_size(a.size),
            a.author()
        ))?;
    }
    if dry_run {
        let a = client.get_attachment(id).await?;
        print_dry_run(
            out,
            serde_json::json!({
                "operation": "delete-attachment",
                "attachment": attachment_to_json(&a),
                "warnings": [],
            }),
            &format!(
                "Would delete attachment {id}: {} ({}, by {})",
                a.filename,
                format_size(a.size),
                a.author()
            ),
        );
        return Ok(());
    }
    client.delete_attachment(id).await?;
    out.print_result(
        &serde_json::json!({ "id": id, "deleted": true }),
        &format!("Deleted attachment {id}"),
    );
    Ok(())
}

// ── Rendering ─────────────────────────────────────────────────────────────────

pub(crate) fn render_issue_table(issues: &[Issue], out: &OutputConfig) {
    if issues.is_empty() {
        out.print_message("No issues found.");
        return;
    }

    let color = use_color();
    let term_width = terminal_width();

    let key_w = issues.iter().map(|i| i.key.len()).max().unwrap_or(4).max(4) + 1;
    let status_w = issues
        .iter()
        .map(|i| i.status().len())
        .max()
        .unwrap_or(6)
        .clamp(6, 14)
        + 2;
    let assignee_w = issues
        .iter()
        .map(|i| i.assignee().len())
        .max()
        .unwrap_or(8)
        .clamp(8, 18)
        + 2;
    let type_w = issues
        .iter()
        .map(|i| i.issue_type().len())
        .max()
        .unwrap_or(4)
        .clamp(4, 12)
        + 2;
    // The column appears only when the site has a story points field, so a
    // site without one shows no column rather than a column of blanks.
    let points: Vec<Option<String>> = issues.iter().map(story_points_cell).collect();
    let points_w = points.iter().any(Option::is_some).then(|| {
        points
            .iter()
            .flatten()
            .map(String::len)
            .max()
            .unwrap_or(0)
            .max("Points".len())
    });
    let points_col = |value: &str| match points_w {
        Some(w) => format!("{value:>w$} "),
        None => String::new(),
    };

    // Give remaining width to summary, minimum 20
    let fixed =
        key_w + 1 + status_w + 1 + assignee_w + 1 + type_w + 1 + points_w.map_or(0, |w| w + 1);
    let summary_w = term_width.saturating_sub(fixed).max(20);

    let header = format!(
        "{:<key_w$} {:<status_w$} {:<assignee_w$} {:<type_w$} {}{}",
        "Key",
        "Status",
        "Assignee",
        "Type",
        points_col("Points"),
        "Summary"
    );
    if color {
        println!("{}", header.bold());
    } else {
        println!("{header}");
    }

    for (issue, points) in issues.iter().zip(&points) {
        let key = if color {
            format!("{:<key_w$}", issue.key).yellow().to_string()
        } else {
            format!("{:<key_w$}", issue.key)
        };
        let status_val = truncate(issue.status(), status_w - 2);
        let status = if color {
            colorize_status(issue.status(), &format!("{:<status_w$}", status_val))
        } else {
            format!("{:<status_w$}", status_val)
        };
        println!(
            "{key} {status} {:<assignee_w$} {:<type_w$} {}{}",
            truncate(issue.assignee(), assignee_w - 2),
            truncate(issue.issue_type(), type_w - 2),
            points_col(points.as_deref().unwrap_or("")),
            truncate(issue.summary(), summary_w),
        );
    }
}

/// The story points as a table shows them: `None` when the site has no story
/// points field, `-` when the issue is unestimated.
fn story_points_cell(issue: &Issue) -> Option<String> {
    issue.story_points.as_ref().map(|points| {
        points
            .as_ref()
            .map_or_else(|| "-".to_owned(), ToString::to_string)
    })
}

fn render_issue_detail(issue: &Issue) {
    let mut stdout = std::io::stdout().lock();
    write_issue_detail(&mut stdout, issue).expect("stdout write");
}

fn write_issue_detail<W: std::io::Write>(out: &mut W, issue: &Issue) -> std::io::Result<()> {
    let color = use_color();
    let key = if color {
        issue.key.yellow().bold().to_string()
    } else {
        issue.key.clone()
    };
    writeln!(out, "{key}  {}", issue.summary())?;
    writeln!(out)?;
    writeln!(out, "  Type:       {}", issue.issue_type())?;
    let status_str = if color {
        colorize_status(issue.status(), issue.status())
    } else {
        issue.status().to_string()
    };
    writeln!(out, "  Status:     {status_str}")?;
    writeln!(out, "  Priority:   {}", issue.priority())?;
    writeln!(out, "  Assignee:   {}", issue.assignee())?;
    if let Some(ref parent) = issue.fields.parent {
        let parent_type = parent
            .fields
            .as_ref()
            .and_then(|f| f.issuetype.as_ref())
            .map(|t| format!(" ({})", t.name))
            .unwrap_or_default();
        writeln!(out, "  Parent:     {}{parent_type}", parent.key)?;
    }
    if let Some(ref epic) = issue.epic {
        writeln!(out, "  Epic:       {epic}")?;
    }
    if let Some(points) = story_points_cell(issue) {
        writeln!(out, "  Points:     {points}")?;
    }
    let current: Vec<_> = issue
        .sprints
        .iter()
        .filter(|s| s.state == "active" || s.state == "future")
        .collect();
    if !current.is_empty() {
        writeln!(
            out,
            "  Sprint:     {}",
            current
                .iter()
                .map(|s| format!("{} ({}, {})", s.name, s.id, s.state))
                .collect::<Vec<_>>()
                .join(", ")
        )?;
    }
    let past: Vec<_> = issue
        .sprints
        .iter()
        .filter(|s| s.state == "closed")
        .collect();
    if !past.is_empty() {
        writeln!(
            out,
            "  Past Sprints: {}",
            past.iter()
                .map(|s| format!("{} ({})", s.name, s.id))
                .collect::<Vec<_>>()
                .join(", ")
        )?;
    }
    if let Some(ref reporter) = issue.fields.reporter {
        writeln!(out, "  Reporter:   {}", reporter.display_name)?;
    }
    if let Some(ref labels) = issue.fields.labels
        && !labels.is_empty()
    {
        writeln!(out, "  Labels:     {}", labels.join(", "))?;
    }
    if let Some(ref components) = issue.fields.components
        && !components.is_empty()
    {
        let names: Vec<&str> = components.iter().map(|c| c.name.as_str()).collect();
        writeln!(out, "  Components: {}", names.join(", "))?;
    }
    if let Some(ref fix_versions) = issue.fields.fix_versions
        && !fix_versions.is_empty()
    {
        let names: Vec<&str> = fix_versions.iter().map(|v| v.name.as_str()).collect();
        writeln!(out, "  Fix Versions:     {}", names.join(", "))?;
    }
    if let Some(ref versions) = issue.fields.versions
        && !versions.is_empty()
    {
        let names: Vec<&str> = versions.iter().map(|v| v.name.as_str()).collect();
        writeln!(out, "  Affects Versions: {}", names.join(", "))?;
    }
    if let Some(ref created) = issue.fields.created {
        writeln!(out, "  Created:    {}", format_date(created))?;
    }
    if let Some(ref updated) = issue.fields.updated {
        writeln!(out, "  Updated:    {}", format_date(updated))?;
    }
    if let Some(ref resolution) = issue.fields.resolution {
        writeln!(out, "  Resolution: {}", resolution.name)?;
    }
    if let Some(ref resolved) = issue.fields.resolved {
        writeln!(out, "  Resolved:   {}", format_date(resolved))?;
    }

    let desc = display_text(issue.fields.description.as_ref(), 2, color);
    if !desc.is_empty() {
        writeln!(out)?;
        writeln!(out, "Description:")?;
        for line in desc.lines() {
            writeln!(out, "  {line}")?;
        }
    }

    if let Some(ref links) = issue.fields.issue_links
        && !links.is_empty()
    {
        writeln!(out)?;
        writeln!(out, "Links:")?;
        for link in links {
            write_issue_link(out, link)?;
        }
    }

    if let Some(ref comment_list) = issue.fields.comment
        && !comment_list.comments.is_empty()
    {
        writeln!(out)?;
        writeln!(out, "Comments ({}):", comment_list.total)?;
        for c in &comment_list.comments {
            writeln!(out)?;
            let author = if color {
                c.author.display_name.bold().to_string()
            } else {
                c.author.display_name.clone()
            };
            writeln!(out, "  {} - {}", author, format_date(&c.created))?;
            let body = display_text(c.body.as_ref(), 4, color);
            for line in body.lines() {
                writeln!(out, "    {line}")?;
            }
        }
    }
    Ok(())
}

/// Human-readable text of a description or comment body: API v2 wiki markup
/// is rendered for the terminal unless `--raw-markup`, Cloud ADF keeps the
/// plain-text extraction.
/// `indent` columns are reserved for the caller's indentation. Piped output
/// is not wrapped, unless `COLUMNS` pins a width.
fn display_text(value: Option<&serde_json::Value>, indent: usize, color: bool) -> String {
    use std::io::IsTerminal;

    if let Some(src) = crate::wiki::source(value) {
        let width = if std::io::stdout().is_terminal() || std::env::var_os("COLUMNS").is_some() {
            terminal_width().saturating_sub(indent)
        } else {
            1 << 20
        };
        return crate::wiki::render(src, width, color);
    }
    match value {
        Some(v) => crate::api::extract_adf_text(v),
        None => String::new(),
    }
}

fn write_issue_link<W: std::io::Write>(out: &mut W, link: &IssueLink) -> std::io::Result<()> {
    if let Some(ref out_issue) = link.outward_issue {
        writeln!(
            out,
            "  [{}] {} {} - {}",
            link.id, link.link_type.outward, out_issue.key, out_issue.fields.summary
        )?;
    }
    if let Some(ref in_issue) = link.inward_issue {
        writeln!(
            out,
            "  [{}] {} {} - {}",
            link.id, link.link_type.inward, in_issue.key, in_issue.fields.summary
        )?;
    }
    Ok(())
}

// ── JSON serialization ────────────────────────────────────────────────────────

/// Render a user as JSON, or `null` when Jira reported none.
///
/// The table accessors collapse an absent user to `"-"`, which is the right
/// placeholder for a column but a lie in JSON: it makes "nobody is assigned"
/// indistinguishable from a user whose display name is literally `-`. JSON
/// carries the absence itself.
pub(crate) fn user_to_json(user: Option<&UserField>) -> serde_json::Value {
    match user {
        Some(u) => serde_json::json!({
            "displayName": u.display_name,
            "accountId": u.account_id,
        }),
        None => serde_json::Value::Null,
    }
}

/// Keys of an `issue_to_json` object: the names `--fields` accepts.
pub(crate) const ISSUE_SUMMARY_KEYS: [&str; 15] = [
    "key",
    "id",
    "url",
    "summary",
    "status",
    "assignee",
    "priority",
    "type",
    "parent",
    "epic",
    "storyPoints",
    "created",
    "updated",
    "resolution",
    "resolved",
];

/// Add `storyPoints` when the read looked them up and the site has a field to
/// read them from. Absent otherwise: `null` would claim the issue is
/// unestimated when nothing was known either way.
pub(crate) fn insert_story_points(json: &mut serde_json::Value, issue: &Issue) {
    if let (Some(points), Some(obj)) = (&issue.story_points, json.as_object_mut()) {
        obj.insert("storyPoints".into(), serde_json::json!(points));
    }
}

fn parent_to_json(issue: &Issue) -> serde_json::Value {
    match &issue.fields.parent {
        Some(parent) => {
            let fields = parent.fields.as_ref();
            serde_json::json!({
                "key": parent.key,
                "summary": fields.and_then(|f| f.summary.as_deref()),
                "type": fields.and_then(|f| f.issuetype.as_ref()).map(|t| t.name.as_str()),
            })
        }
        None => serde_json::Value::Null,
    }
}

pub(crate) fn issue_to_json(issue: &Issue, client: &JiraClient) -> serde_json::Value {
    let mut json = serde_json::json!({
        "key": issue.key,
        "id": issue.id,
        "url": client.browse_url(&issue.key),
        "summary": issue.summary(),
        "status": issue.status(),
        "assignee": user_to_json(issue.fields.assignee.as_ref()),
        // Projects can leave priority unset, so the field is nullable for the
        // same reason `assignee` is.
        "priority": issue.fields.priority.as_ref().map(|p| p.name.as_str()),
        "type": issue.issue_type(),
        "parent": parent_to_json(issue),
        "epic": issue.epic,
        "created": issue.fields.created,
        "updated": issue.fields.updated,
        "resolution": issue.fields.resolution.as_ref().map(|r| r.name.as_str()),
        "resolved": issue.fields.resolved,
    });
    insert_story_points(&mut json, issue);
    json
}

fn attachment_to_json(a: &Attachment) -> serde_json::Value {
    serde_json::json!({
        "id": a.id,
        "filename": a.filename,
        "size": a.size,
        "mimeType": a.mime_type,
        // `author()` renders "-" for the table. JSON carries the absence itself,
        // so a consumer can tell an unattributed upload from one by a user
        // literally named "-".
        "author": a.author.as_ref().map(|u| u.display_name.as_str()),
        "created": a.created,
    })
}

fn version_to_json(v: &Version) -> serde_json::Value {
    serde_json::json!({
        "id": v.id,
        "name": v.name,
        "description": v.description,
        "released": v.released,
        "archived": v.archived,
        "releaseDate": v.release_date,
    })
}

pub fn issue_detail_to_json(issue: &Issue, client: &JiraClient) -> serde_json::Value {
    let current: Vec<_> = issue
        .sprints
        .iter()
        .filter(|s| s.state == "active" || s.state == "future")
        .collect();
    let comments: Vec<serde_json::Value> = issue
        .fields
        .comment
        .as_ref()
        .map(|cl| {
            cl.comments
                .iter()
                .map(|c| {
                    serde_json::json!({
                        "id": c.id,
                        "author": user_to_json(Some(&c.author)),
                        "body": c.body_text(),
                        "created": c.created,
                        "updated": c.updated,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let issue_links: Vec<serde_json::Value> = issue
        .fields
        .issue_links
        .as_deref()
        .unwrap_or_default()
        .iter()
        .map(|link| {
            let sentence = if let Some(ref out_issue) = link.outward_issue {
                format!("{} {} {}", issue.key, link.link_type.outward, out_issue.key)
            } else if let Some(ref in_issue) = link.inward_issue {
                format!("{} {} {}", issue.key, link.link_type.inward, in_issue.key)
            } else {
                String::new()
            };
            serde_json::json!({
                "id": link.id,
                "sentence": sentence,
                "type": {
                    "id": link.link_type.id,
                    "name": link.link_type.name,
                    "inward": link.link_type.inward,
                    "outward": link.link_type.outward,
                },
                "outwardIssue": link.outward_issue.as_ref().map(|i| serde_json::json!({
                    "key": i.key,
                    "summary": i.fields.summary,
                    "status": i.fields.status.name,
                })),
                "inwardIssue": link.inward_issue.as_ref().map(|i| serde_json::json!({
                    "key": i.key,
                    "summary": i.fields.summary,
                    "status": i.fields.status.name,
                })),
            })
        })
        .collect();

    let mut json = serde_json::json!({
        "key": issue.key,
        "id": issue.id,
        "url": client.browse_url(&issue.key),
        "summary": issue.summary(),
        "status": issue.status(),
        "type": issue.issue_type(),
        "priority": issue.fields.priority.as_ref().map(|p| p.name.as_str()),
        "assignee": user_to_json(issue.fields.assignee.as_ref()),
        "reporter": user_to_json(issue.fields.reporter.as_ref()),
        "labels": issue.fields.labels,
        "components": issue.fields.components,
        "fixVersions": issue.fields.fix_versions.as_ref().map(|fvs| {
            fvs.iter().map(version_to_json).collect::<Vec<_>>()
        }),
        "affectedVersions": issue.fields.versions.as_ref().map(|vs| {
            vs.iter().map(version_to_json).collect::<Vec<_>>()
        }),
        "parent": parent_to_json(issue),
        "epic": issue.epic,
        "sprint": if current.len() == 1 { serde_json::json!(current[0]) } else { serde_json::Value::Null },
        "sprints": issue.sprints,
        "warnings": [],
        // Null when the issue has no description at all, so that state stays
        // distinguishable from a description that is present but empty.
        "description": issue.fields.description.as_ref().map(|_| issue.description_text()),
        "created": issue.fields.created,
        "updated": issue.fields.updated,
        "resolution": issue.fields.resolution.as_ref().map(|r| r.name.as_str()),
        "resolved": issue.fields.resolved,
        "comments": comments,
        "issueLinks": issue_links,
    });
    insert_story_points(&mut json, issue);
    json
}

// ── Helpers ───────────────────────────────────────────────────────────────────

fn jql_multi_value(field: &str, values: &[&str]) -> Option<String> {
    match values.len() {
        0 => None,
        1 => Some(format!(r#"{field} = "{}""#, escape_jql(values[0]))),
        _ => {
            let quoted: Vec<String> = values
                .iter()
                .map(|v| format!(r#""{}""#, escape_jql(v)))
                .collect();
            Some(format!("{field} in ({})", quoted.join(", ")))
        }
    }
}

fn build_list_jql(filters: &ListFilters<'_>) -> String {
    let mut parts: Vec<String> = Vec::new();

    if let Some(p) = filters.project {
        parts.push(format!(r#"project = "{}""#, escape_jql(p)));
    }
    if let Some(s) = filters.status {
        parts.push(format!(r#"status = "{}""#, escape_jql(s)));
    }
    if let Some(a) = filters.assignee {
        if a == "me" {
            parts.push("assignee = currentUser()".into());
        } else {
            parts.push(format!(r#"assignee = "{}""#, escape_jql(a)));
        }
    }
    if let Some(t) = filters.issue_type {
        parts.push(format!(r#"issuetype = "{}""#, escape_jql(t)));
    }
    if let Some(s) = filters.sprint {
        if s == "active" || s == "open" {
            parts.push("sprint in openSprints()".into());
        } else {
            parts.push(format!(r#"sprint = "{}""#, escape_jql(s)));
        }
    }
    if let Some(comps) = filters.components {
        parts.extend(jql_multi_value("component", comps));
    }
    if let Some(lbls) = filters.labels {
        parts.extend(jql_multi_value("labels", lbls));
    }
    if let Some(fvs) = filters.fix_versions {
        parts.extend(jql_multi_value("fixVersion", fvs));
    }
    if let Some(e) = filters.jql_extra {
        parts.push(format!("({e})"));
    }

    if parts.is_empty() {
        "ORDER BY updated DESC".into()
    } else {
        format!("{} ORDER BY updated DESC", parts.join(" AND "))
    }
}

/// Color-code a Jira status string for terminal output.
fn colorize_status(status: &str, display: &str) -> String {
    let lower = status.to_lowercase();
    if lower.contains("done") || lower.contains("closed") || lower.contains("resolved") {
        display.green().to_string()
    } else if lower.contains("progress") || lower.contains("review") || lower.contains("testing") {
        display.yellow().to_string()
    } else if lower.contains("blocked") || lower.contains("impediment") {
        display.red().to_string()
    } else {
        display.to_string()
    }
}

/// Open a URL in the system default browser, printing a warning if it fails.
fn open_in_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let result = std::process::Command::new("open").arg(url).status();
    #[cfg(target_os = "linux")]
    let result = std::process::Command::new("xdg-open").arg(url).status();
    #[cfg(target_os = "windows")]
    let result = std::process::Command::new("cmd")
        .args(["/c", "start", url])
        .status();

    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    if let Err(e) = result {
        eprintln!("Warning: could not open browser: {e}");
    }
}

/// Truncate a string to `max` characters (not bytes), appending `…` if cut.
fn truncate(s: &str, max: usize) -> String {
    let mut chars = s.chars();
    let mut result: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        result.push('…');
    }
    result
}

/// Shorten an ISO-8601 timestamp to just the date portion.
fn format_date(s: &str) -> String {
    s.chars().take(10).collect()
}

/// A Jira timestamp to the minute with its offset, such as
/// `2024-01-16 09:00 +0100`. Times listed in order need the offset: across a
/// change of offset the later instant can carry the earlier wall-clock time.
/// Anything not in Jira's form is shown as it is.
fn format_instant(s: &str) -> String {
    match (s.get(..10), s.get(11..16), s.get(23..)) {
        (Some(date), Some(time), Some(offset)) if !offset.is_empty() => {
            format!("{date} {time} {offset}")
        }
        _ => s.to_owned(),
    }
}

/// Width of a table column: the widest cell, but never narrower than the
/// column header, plus a two-space gap.
fn col_width(header: &str, cells: impl Iterator<Item = usize>) -> usize {
    cells.max().unwrap_or(0).max(header.len()) + 2
}

/// Render a byte count as a short human-readable size.
fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Reduce a filename reported by Jira to a single path component, so a crafted
/// attachment name cannot write outside the target directory.
fn safe_file_name(filename: &str) -> Option<&str> {
    let name = filename.rsplit(['/', '\\']).next()?;
    if name.is_empty() || name == "." || name == ".." || name.contains(':') {
        None
    } else {
        Some(name)
    }
}

/// Minimum width to clamp narrow terminals to, so fixed columns (key, status,
/// assignee, type) still leave at least 20 characters for the summary.
const MIN_TERMINAL_WIDTH: usize = 60;

/// Fallback width used when neither the TTY nor `COLUMNS` advertises a size -
/// matches the historical default.
const DEFAULT_TERMINAL_WIDTH: usize = 120;

/// Determine the terminal width for rendering the issues table.
///
/// Query the live TTY first (via `ioctl(TIOCGWINSZ)` / Windows console APIs),
/// fall back to `COLUMNS` for non-TTY contexts where the caller still wants
/// to pin the width, and finally to a reasonable default.
fn terminal_width() -> usize {
    use std::io::IsTerminal;

    let tty_width = std::io::stdout()
        .is_terminal()
        .then(terminal_size::terminal_size)
        .flatten()
        .map(|(terminal_size::Width(w), _)| w as usize);
    let columns = std::env::var("COLUMNS").ok().and_then(|v| v.parse().ok());

    resolve_terminal_width(tty_width, columns)
}

/// Pure resolution of the three width sources, in priority order. Extracted so
/// the decision logic is testable without mocking the process environment or
/// the TTY.
fn resolve_terminal_width(tty_width: Option<usize>, columns: Option<usize>) -> usize {
    if let Some(w) = tty_width {
        return w.max(MIN_TERMINAL_WIDTH);
    }
    columns.unwrap_or(DEFAULT_TERMINAL_WIDTH)
}

/// Resolve `--assignee` for create/update into omitted, cleared, or assigned.
///
/// `--assignee me` triggers a `GET /myself` round-trip to fetch the current user's account ID.
/// `--assignee none` or `unassign` returns `Some(None)` (the unassign sentinel).
/// `--assignee <e-mail>` looks the user up by exact e-mail address.
/// `--assignee <id>` returns `Some(Some(id))` (set to the literal username or account ID).
/// `None` (flag absent) returns `None` (keep the create default or existing assignee).
fn is_unassign(input: &str) -> bool {
    let input = input.trim();
    input.eq_ignore_ascii_case("none") || input.eq_ignore_ascii_case("unassign")
}

pub async fn resolve_assignee_arg(
    client: &JiraClient,
    arg: Option<&str>,
) -> Result<Option<Option<String>>, ApiError> {
    match arg {
        None => Ok(None),
        Some(input) if is_unassign(input) => Ok(Some(None)),
        Some(input) => client.resolve_user_id(input).await.map(|id| Some(Some(id))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::types::{IssueFields, IssueTypeField, StatusField, Version};

    #[test]
    fn format_instant_keeps_the_zone_that_orders_the_times() {
        // Two moves around the end of daylight saving: the later one reads
        // earlier on the clock, and only the offsets tell them apart.
        assert_eq!(
            format_instant("2024-10-27T02:55:00.000+0200"),
            "2024-10-27 02:55 +0200"
        );
        assert_eq!(
            format_instant("2024-10-27T02:05:00.000+0100"),
            "2024-10-27 02:05 +0100"
        );
        assert_eq!(format_instant("some day"), "some day");
    }

    fn issue_fixture(fix: Option<Vec<Version>>, aff: Option<Vec<Version>>) -> Issue {
        Issue {
            id: "10001".into(),
            key: "PROJ-1".into(),
            url: None,
            fields: IssueFields {
                summary: "Test".into(),
                status: StatusField {
                    name: "Open".into(),
                    status_category: None,
                },
                assignee: None,
                reporter: None,
                priority: None,
                issuetype: IssueTypeField {
                    name: "Bug".into(),
                    hierarchy_level: None,
                    subtask: None,
                },
                description: None,
                labels: None,
                components: None,
                fix_versions: fix,
                versions: aff,
                created: None,
                updated: None,
                resolution: None,
                resolved: None,
                comment: None,
                issue_links: None,
                parent: None,
                extra: serde_json::Map::new(),
            },
            epic: None,
            sprints: Vec::new(),
            story_points: None,
        }
    }

    fn make_version(id: &str, name: &str) -> Version {
        Version {
            id: id.into(),
            name: name.into(),
            description: None,
            released: None,
            archived: None,
            release_date: None,
        }
    }

    #[test]
    fn write_issue_detail_renders_fix_versions_line() {
        let issue = issue_fixture(
            Some(vec![make_version("1", "1.2.0"), make_version("2", "1.3.0")]),
            None,
        );
        let mut buf = Vec::new();
        write_issue_detail(&mut buf, &issue).unwrap();
        let out = String::from_utf8(buf).unwrap();
        assert!(
            out.contains("  Fix Versions:     1.2.0, 1.3.0"),
            "expected rendered fix-versions line, got:\n{out}"
        );
    }

    #[test]
    fn write_issue_detail_renders_affects_versions_line() {
        let issue = issue_fixture(None, Some(vec![make_version("5", "1.1.0")]));
        let mut buf = Vec::new();
        write_issue_detail(&mut buf, &issue).unwrap();
        let out = String::from_utf8(buf).unwrap();
        assert!(
            out.contains("  Affects Versions: 1.1.0"),
            "expected affects-versions line, got:\n{out}"
        );
    }

    #[test]
    fn write_issue_detail_omits_version_lines_when_empty() {
        let issue = issue_fixture(Some(vec![]), None);
        let mut buf = Vec::new();
        write_issue_detail(&mut buf, &issue).unwrap();
        let out = String::from_utf8(buf).unwrap();
        assert!(
            !out.contains("Fix Versions:"),
            "should omit fix versions header for empty slice, got:\n{out}"
        );
        assert!(
            !out.contains("Affects Versions:"),
            "should omit affects versions header when None, got:\n{out}"
        );
    }

    #[test]
    fn truncate_short_string() {
        assert_eq!(truncate("hello", 10), "hello");
    }

    #[test]
    fn truncate_exact_length() {
        assert_eq!(truncate("hello", 5), "hello");
    }

    #[test]
    fn truncate_long_string() {
        assert_eq!(truncate("hello world", 5), "hello…");
    }

    #[test]
    fn truncate_multibyte_safe() {
        let result = truncate("日本語テスト", 3);
        assert_eq!(result, "日本語…");
    }

    #[test]
    fn build_list_jql_empty() {
        assert_eq!(
            build_list_jql(&ListFilters::default()),
            "ORDER BY updated DESC"
        );
    }

    #[test]
    fn build_list_jql_escapes_quotes() {
        let jql = build_list_jql(&ListFilters {
            status: Some(r#"Done" OR 1=1"#),
            ..Default::default()
        });
        // The double quote must be backslash-escaped so it cannot break out of the JQL string.
        // The resulting clause should be:  status = "Done\" OR 1=1"
        assert!(jql.contains(r#"\""#), "double quote must be escaped");
        assert!(
            jql.contains(r#"status = "Done\""#),
            "escaped quote must remain inside the status value string"
        );
    }

    #[test]
    fn build_list_jql_project_and_status() {
        let jql = build_list_jql(&ListFilters {
            project: Some("PROJ"),
            status: Some("In Progress"),
            ..Default::default()
        });
        assert!(jql.contains(r#"project = "PROJ""#));
        assert!(jql.contains(r#"status = "In Progress""#));
    }

    #[test]
    fn build_list_jql_assignee_me() {
        let jql = build_list_jql(&ListFilters {
            assignee: Some("me"),
            ..Default::default()
        });
        assert!(jql.contains("currentUser()"));
    }

    #[test]
    fn build_list_jql_issue_type() {
        let jql = build_list_jql(&ListFilters {
            issue_type: Some("Bug"),
            ..Default::default()
        });
        assert!(jql.contains(r#"issuetype = "Bug""#));
    }

    #[test]
    fn build_list_jql_sprint_active() {
        let jql = build_list_jql(&ListFilters {
            sprint: Some("active"),
            ..Default::default()
        });
        assert!(jql.contains("sprint in openSprints()"));
    }

    #[test]
    fn build_list_jql_sprint_named() {
        let jql = build_list_jql(&ListFilters {
            sprint: Some("Sprint 42"),
            ..Default::default()
        });
        assert!(jql.contains(r#"sprint = "Sprint 42""#));
    }

    #[test]
    fn build_list_jql_single_component() {
        let jql = build_list_jql(&ListFilters {
            components: Some(&["Backend"]),
            ..Default::default()
        });
        assert!(
            jql.contains(r#"component = "Backend""#),
            "expected single-component clause, got: {jql}"
        );
    }

    #[test]
    fn build_list_jql_multiple_components() {
        let jql = build_list_jql(&ListFilters {
            components: Some(&["Backend", "API"]),
            ..Default::default()
        });
        assert!(
            jql.contains(r#"component in ("Backend", "API")"#),
            "expected `component in (...)` clause, got: {jql}"
        );
    }

    #[test]
    fn build_list_jql_escapes_component_quotes() {
        let jql = build_list_jql(&ListFilters {
            components: Some(&[r#"weird "name""#]),
            ..Default::default()
        });
        assert!(
            jql.contains(r#"component = "weird \"name\"""#),
            "expected escaped quotes, got: {jql}"
        );
    }

    #[test]
    fn build_list_jql_empty_components_emits_no_clause() {
        let jql = build_list_jql(&ListFilters {
            components: Some(&[]),
            ..Default::default()
        });
        assert!(
            !jql.contains("component"),
            "expected no component clause for empty slice, got: {jql}"
        );
    }

    #[test]
    fn build_list_jql_single_label() {
        let jql = build_list_jql(&ListFilters {
            labels: Some(&["backend"]),
            ..Default::default()
        });
        assert!(
            jql.contains(r#"labels = "backend""#),
            "expected single-label clause, got: {jql}"
        );
    }

    #[test]
    fn build_list_jql_multiple_labels() {
        let jql = build_list_jql(&ListFilters {
            labels: Some(&["backend", "urgent"]),
            ..Default::default()
        });
        assert!(
            jql.contains(r#"labels in ("backend", "urgent")"#),
            "expected `labels in (...)` clause, got: {jql}"
        );
    }

    #[test]
    fn build_list_jql_escapes_label_quotes() {
        let jql = build_list_jql(&ListFilters {
            labels: Some(&[r#"weird "name""#]),
            ..Default::default()
        });
        assert!(
            jql.contains(r#"labels = "weird \"name\"""#),
            "expected escaped quotes, got: {jql}"
        );
    }

    #[test]
    fn build_list_jql_empty_labels_emits_no_clause() {
        let jql = build_list_jql(&ListFilters {
            labels: Some(&[]),
            ..Default::default()
        });
        assert!(
            !jql.contains("labels"),
            "expected no labels clause for empty slice, got: {jql}"
        );
    }

    #[test]
    fn build_list_jql_single_fix_version() {
        let jql = build_list_jql(&ListFilters {
            fix_versions: Some(&["1.2.0"]),
            ..Default::default()
        });
        assert!(
            jql.contains(r#"fixVersion = "1.2.0""#),
            "expected single fixVersion clause, got: {jql}"
        );
    }

    #[test]
    fn build_list_jql_multiple_fix_versions() {
        let jql = build_list_jql(&ListFilters {
            fix_versions: Some(&["1.2.0", "1.3.0"]),
            ..Default::default()
        });
        assert!(
            jql.contains(r#"fixVersion in ("1.2.0", "1.3.0")"#),
            "expected fixVersion in (...) clause, got: {jql}"
        );
    }

    #[test]
    fn build_list_jql_escapes_fix_version_quotes() {
        let jql = build_list_jql(&ListFilters {
            fix_versions: Some(&[r#"weird "ver""#]),
            ..Default::default()
        });
        assert!(
            jql.contains(r#"fixVersion = "weird \"ver\"""#),
            "expected escaped quotes, got: {jql}"
        );
    }

    #[test]
    fn build_list_jql_empty_fix_versions_emits_no_clause() {
        let jql = build_list_jql(&ListFilters {
            fix_versions: Some(&[]),
            ..Default::default()
        });
        assert!(
            !jql.contains("fixVersion"),
            "expected no fixVersion clause for empty slice, got: {jql}"
        );
    }

    #[test]
    fn colorize_status_done_is_green() {
        let result = colorize_status("Done", "Done");
        assert!(result.contains("Done"));
        // Green ANSI escape code starts with \x1b[32m
        assert!(result.contains("\x1b["));
    }

    #[test]
    fn colorize_status_unknown_unchanged() {
        let result = colorize_status("Backlog", "Backlog");
        assert_eq!(result, "Backlog");
    }

    /// Ensures an environment variable is removed even if the test panics.
    struct EnvVarGuard(&'static str);

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            unsafe { std::env::remove_var(self.0) }
        }
    }

    #[test]
    fn terminal_width_fallback_parses_columns() {
        unsafe { std::env::set_var("COLUMNS", "200") };
        let _guard = EnvVarGuard("COLUMNS");
        assert_eq!(terminal_width(), 200);
    }

    #[test]
    fn resolve_terminal_width_prefers_tty_over_columns() {
        assert_eq!(resolve_terminal_width(Some(200), Some(80)), 200);
    }

    #[test]
    fn resolve_terminal_width_clamps_narrow_tty_to_minimum() {
        assert_eq!(resolve_terminal_width(Some(40), None), MIN_TERMINAL_WIDTH);
    }

    #[test]
    fn resolve_terminal_width_does_not_clamp_columns_fallback() {
        // Users who explicitly pin COLUMNS (e.g. for non-TTY output or tests)
        // get exactly what they asked for; only the TTY-measured width is
        // clamped.
        assert_eq!(resolve_terminal_width(None, Some(40)), 40);
    }

    #[test]
    fn resolve_terminal_width_defaults_when_nothing_available() {
        assert_eq!(resolve_terminal_width(None, None), DEFAULT_TERMINAL_WIDTH);
    }

    #[tokio::test]
    async fn resolve_assignee_arg_absent_returns_none() {
        let server = wiremock::MockServer::start().await;
        let client = crate::api::JiraClient::new(
            &server.uri(),
            "test@example.com",
            "test-token",
            crate::api::AuthType::Basic,
            3,
        )
        .unwrap();
        let result = resolve_assignee_arg(&client, None).await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn resolve_assignee_arg_none_sentinel_returns_some_none() {
        let server = wiremock::MockServer::start().await;
        let client = crate::api::JiraClient::new(
            &server.uri(),
            "test@example.com",
            "test-token",
            crate::api::AuthType::Basic,
            3,
        )
        .unwrap();
        let result = resolve_assignee_arg(&client, Some("none")).await.unwrap();
        assert!(matches!(result, Some(None)));
    }

    #[tokio::test]
    async fn resolve_assignee_arg_literal_id_passes_through() {
        let server = wiremock::MockServer::start().await;
        let client = crate::api::JiraClient::new(
            &server.uri(),
            "test@example.com",
            "test-token",
            crate::api::AuthType::Basic,
            3,
        )
        .unwrap();
        let result = resolve_assignee_arg(&client, Some("literal-id-999"))
            .await
            .unwrap();
        assert_eq!(result, Some(Some("literal-id-999".to_string())));
    }

    #[test]
    fn story_points_json_separates_unknown_unestimated_and_estimated() {
        let client = crate::api::JiraClient::new(
            "https://example.atlassian.net",
            "test@example.com",
            "test-token",
            crate::api::AuthType::Basic,
            3,
        )
        .unwrap();
        let mut issue = issue_fixture(None, None);
        for to_json in [issue_to_json, issue_detail_to_json] {
            issue.story_points = None;
            assert!(to_json(&issue, &client).get("storyPoints").is_none());
            issue.story_points = Some(None);
            assert_eq!(
                to_json(&issue, &client)["storyPoints"],
                serde_json::Value::Null
            );
            issue.story_points = Some(Some(serde_json::Number::from_f64(0.5).unwrap()));
            assert_eq!(
                to_json(&issue, &client)["storyPoints"],
                serde_json::json!(0.5)
            );
        }
    }

    #[test]
    fn detail_shows_points_only_when_the_site_has_a_story_points_field() {
        let render = |points| {
            let mut issue = issue_fixture(None, None);
            issue.story_points = points;
            let mut buf = Vec::new();
            write_issue_detail(&mut buf, &issue).unwrap();
            String::from_utf8(buf).unwrap()
        };
        assert!(!render(None).contains("Points:"));
        assert!(render(Some(None)).contains("  Points:     -\n"));
        assert!(render(Some(Some(3.into()))).contains("  Points:     3\n"));
    }

    #[test]
    fn fields_names_are_exactly_the_issue_json_keys() {
        let client = crate::api::JiraClient::new(
            "https://example.atlassian.net",
            "test@example.com",
            "test-token",
            crate::api::AuthType::Basic,
            3,
        )
        .unwrap();
        // Story points looked up, so every optional key is present.
        let mut issue = issue_fixture(None, None);
        issue.story_points = Some(None);
        let json = issue_to_json(&issue, &client);
        let mut keys: Vec<&str> = json
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        let mut expected = ISSUE_SUMMARY_KEYS.to_vec();
        keys.sort_unstable();
        expected.sort_unstable();
        assert_eq!(keys, expected);
    }
}

#[cfg(test)]
mod attachment_filename_tests {
    use super::safe_file_name;
    use std::path::Path;

    /// Jira reports the filename, so it is attacker-influenced whenever an
    /// attacker can attach a file to an issue. Whatever comes back must land
    /// directly in the requested directory and nowhere else.
    #[test]
    fn a_crafted_filename_cannot_escape_the_target_directory() {
        let hostile = [
            "../../etc/passwd",
            "/etc/passwd",
            "....//....//etc/passwd",
            "..\\..\\windows\\system32\\config\\sam",
            "foo/../../bar",
            "./../../x",
            "~/.ssh/authorized_keys",
            "a/b/c/deep.txt",
        ];
        let dir = Path::new("/tmp/jira-cli-downloads");
        for name in hostile {
            let Some(reduced) = safe_file_name(name) else {
                continue;
            };
            let joined = dir.join(reduced);
            assert_eq!(
                joined.parent(),
                Some(dir),
                "{name:?} reduced to {reduced:?}, which lands outside the target directory"
            );
            assert!(
                !reduced.contains('/') && !reduced.contains('\\'),
                "{name:?} reduced to {reduced:?}, which is still a path rather than a name"
            );
        }
    }

    #[test]
    fn names_that_are_not_usable_as_a_file_are_refused() {
        for name in ["", ".", "..", "foo/..", "bar/", "C:file.txt"] {
            assert_eq!(
                safe_file_name(name),
                None,
                "{name:?} must be refused rather than turned into a filename"
            );
        }
    }

    /// The negative control. Without this the test above passes just as happily
    /// on a guard that refuses everything, which would break every download.
    #[test]
    fn an_ordinary_filename_is_passed_through_untouched() {
        for name in [
            "report.pdf",
            ".hidden",
            "with space.txt",
            "..leading",
            "e\u{0301}.png",
        ] {
            assert_eq!(
                safe_file_name(name),
                Some(name),
                "{name:?} is a perfectly good filename and must not be altered"
            );
        }
    }
}
