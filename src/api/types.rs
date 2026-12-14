use serde::{Deserialize, Serialize};

/// Jira issue as returned by the search and issue endpoints.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Issue {
    pub id: String,
    pub key: String,
    #[serde(rename = "self")]
    pub url: Option<String>,
    pub fields: IssueFields,
    /// Key of the epic this issue belongs to directly. Filled in by the client
    /// after fetching: from `parent` on Cloud, from the Epic Link field on
    /// Data Center / Server.
    #[serde(skip)]
    pub epic: Option<String>,
    /// Sprint values discovered from Jira Software's instance-specific field.
    #[serde(skip)]
    pub sprints: Vec<IssueSprint>,
    /// Story points, filled in by the client after fetching. `None` when they
    /// were not looked up or the site has no story points field; `Some(None)`
    /// when the issue has no estimate. The number is kept as Jira sent it.
    #[serde(skip)]
    pub story_points: Option<Option<serde_json::Number>>,
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
pub struct IssueSprint {
    pub id: u64,
    pub name: String,
    pub state: String,
}

impl Issue {
    pub fn summary(&self) -> &str {
        &self.fields.summary
    }

    pub fn status(&self) -> &str {
        &self.fields.status.name
    }

    pub fn assignee(&self) -> &str {
        self.fields
            .assignee
            .as_ref()
            .map(|a| a.display_name.as_str())
            .unwrap_or("-")
    }

    pub fn priority(&self) -> &str {
        self.fields
            .priority
            .as_ref()
            .map(|p| p.name.as_str())
            .unwrap_or("-")
    }

    pub fn issue_type(&self) -> &str {
        &self.fields.issuetype.name
    }

    /// Extract plain text from the Atlassian Document Format description.
    pub fn description_text(&self) -> String {
        match &self.fields.description {
            Some(doc) => extract_adf_text(doc),
            None => String::new(),
        }
    }

    /// Construct the browser URL from the site base URL.
    pub fn browser_url(&self, site_url: &str) -> String {
        format!("{site_url}/browse/{}", self.key)
    }

    pub fn components(&self) -> &[Component] {
        self.fields.components.as_deref().unwrap_or(&[])
    }
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct IssueFields {
    pub summary: String,
    pub status: StatusField,
    pub assignee: Option<UserField>,
    pub reporter: Option<UserField>,
    pub priority: Option<PriorityField>,
    pub issuetype: IssueTypeField,
    pub description: Option<serde_json::Value>,
    pub labels: Option<Vec<String>>,
    pub components: Option<Vec<Component>>,
    #[serde(rename = "fixVersions")]
    pub fix_versions: Option<Vec<Version>>,
    /// Affected versions (API field name: `versions`).
    pub versions: Option<Vec<Version>>,
    pub created: Option<String>,
    pub updated: Option<String>,
    /// How the issue was resolved. `None` while it is unresolved.
    pub resolution: Option<ResolutionField>,
    /// When the issue was resolved (API field name: `resolutiondate`).
    #[serde(rename = "resolutiondate")]
    pub resolved: Option<String>,
    pub comment: Option<CommentList>,
    #[serde(rename = "issuelinks")]
    pub issue_links: Option<Vec<IssueLink>>,
    pub parent: Option<ParentIssue>,
    /// Requested fields without a typed slot: the Data Center Epic Link,
    /// Sprint and story points custom fields, whose IDs differ per instance.
    #[serde(flatten, skip_serializing)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// The `parent` field of an issue: a subtask's parent, or on Cloud also the
/// epic above a standard issue.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct ParentIssue {
    pub key: String,
    #[serde(default)]
    pub fields: Option<ParentIssueFields>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct ParentIssueFields {
    pub summary: Option<String>,
    pub issuetype: Option<IssueTypeField>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct StatusField {
    pub name: String,
    /// The workflow category the status belongs to: to do, in progress or done.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_category: Option<StatusCategory>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct UserField {
    pub display_name: String,
    pub email_address: Option<String>,
    /// Cloud: `accountId`. DC/Server: `name` (username).
    #[serde(alias = "name")]
    pub account_id: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct PriorityField {
    pub name: String,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct ResolutionField {
    pub name: String,
}

/// One entry of an issue's changelog: the fields a single edit changed.
#[derive(Debug, Deserialize, Clone)]
pub struct ChangelogEntry {
    pub id: String,
    /// Absent when the user was removed or the change was made anonymously.
    pub author: Option<UserField>,
    pub created: String,
    pub items: Vec<ChangelogItem>,
}

#[derive(Debug, Deserialize, Clone)]
pub struct ChangelogItem {
    /// The field's display name, which a custom field may share with a system one.
    pub field: String,
    /// The field's id, such as `status` or `customfield_10020`. Data Center
    /// leaves it out.
    #[serde(rename = "fieldId")]
    pub field_id: Option<String>,
    /// `jira` for a system field, `custom` for a custom one.
    pub fieldtype: Option<String>,
    #[serde(rename = "fromString")]
    pub from_string: Option<String>,
    #[serde(rename = "toString")]
    pub to_string: Option<String>,
}

/// One move of an issue from one status to another.
#[derive(Debug, Clone)]
pub struct StatusChange {
    pub at: String,
    pub author: Option<UserField>,
    pub from: Option<String>,
    pub to: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct IssueTypeField {
    pub name: String,
    /// Cloud only; `1` is the epic level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hierarchy_level: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtask: Option<bool>,
}

impl IssueTypeField {
    /// Whether the type is a subtask type. Jira states it in `subtask`; the
    /// Cloud hierarchy level, where subtasks sit below zero, is the fallback.
    pub fn is_subtask(&self) -> Option<bool> {
        self.subtask
            .or_else(|| self.hierarchy_level.map(|level| level < 0))
    }
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct CommentList {
    pub comments: Vec<Comment>,
    pub total: usize,
    #[serde(default)]
    pub start_at: usize,
    #[serde(default)]
    pub max_results: usize,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    pub id: String,
    pub author: UserField,
    pub body: Option<serde_json::Value>,
    pub created: String,
    pub updated: Option<String>,
}

impl Comment {
    pub fn body_text(&self) -> String {
        match &self.body {
            Some(doc) => extract_adf_text(doc),
            None => String::new(),
        }
    }
}

/// A file attached to an issue.
#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    #[serde(deserialize_with = "attachment_id")]
    pub id: String,
    pub filename: String,
    pub size: u64,
    pub mime_type: Option<String>,
    pub author: Option<UserField>,
    pub created: String,
}

impl Attachment {
    pub fn mime_type(&self) -> &str {
        self.mime_type.as_deref().unwrap_or("-")
    }

    pub fn author(&self) -> &str {
        self.author
            .as_ref()
            .map(|a| a.display_name.as_str())
            .unwrap_or("-")
    }
}

/// A Jira user returned from the user search endpoint.
#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct User {
    /// Cloud: `accountId`. DC/Server: `name` (username).
    #[serde(alias = "name")]
    pub account_id: String,
    pub display_name: String,
    pub email_address: Option<String>,
}

/// An issue link (relationship between two issues).
#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct IssueLink {
    pub id: String,
    #[serde(rename = "type")]
    pub link_type: IssueLinkType,
    pub outward_issue: Option<LinkedIssue>,
    pub inward_issue: Option<LinkedIssue>,
}

/// The type of an issue link (e.g. "Blocks", "Duplicate").
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct IssueLinkType {
    pub id: String,
    pub name: String,
    pub inward: String,
    pub outward: String,
}

/// A summary view of an issue referenced in a link.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct LinkedIssue {
    pub key: String,
    pub fields: LinkedIssueFields,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct LinkedIssueFields {
    pub summary: String,
    pub status: StatusField,
}

/// A Jira project component (a sub-grouping of issues within a project).
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Component {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
}

/// A Jira project version (a release milestone; also used for affectedVersions).
#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Version {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub released: Option<bool>,
    pub archived: Option<bool>,
    pub release_date: Option<String>,
}

/// A Jira Agile board.
#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Board {
    pub id: u64,
    pub name: String,
    #[serde(rename = "type")]
    pub board_type: String,
}

impl Board {
    /// Unknown board types may support sprints; let the Agile API decide.
    pub(crate) fn may_support_sprints(&self) -> bool {
        !self.board_type.eq_ignore_ascii_case("kanban")
    }
}

/// Paginated board response from the Agile API.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardSearchResponse {
    pub values: Vec<Board>,
    pub is_last: bool,
    #[serde(default)]
    pub start_at: usize,
}

/// A Jira sprint.
#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct Sprint {
    pub id: u64,
    pub name: String,
    pub state: String,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub complete_date: Option<String>,
    pub origin_board_id: Option<u64>,
    #[serde(default)]
    pub goal: Option<String>,
}

/// The parts of a board's configuration this client reads.
#[derive(Debug, Deserialize)]
pub struct BoardConfiguration {
    /// The statistic the board estimates with. Absent when Jira does not
    /// report one for the board.
    #[serde(default)]
    pub estimation: Option<BoardEstimation>,
}

/// A board's estimation statistic: `field` with the field it sums, or another
/// type (Jira reports issue-count estimation as `none`).
#[derive(Debug, Deserialize)]
pub struct BoardEstimation {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub field: Option<EstimationField>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EstimationField {
    pub field_id: String,
    #[serde(default)]
    pub display_name: Option<String>,
}

/// Where a sprint's story points are read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EstimationSource {
    /// The board's own estimation field, the one Jira's sprint views sum.
    Board,
    /// The profile's pinned story points field.
    Profile,
    /// The story points fields discovered in the site's field catalog.
    FieldCatalog,
}

impl EstimationSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Board => "board",
            Self::Profile => "profile",
            Self::FieldCatalog => "fieldCatalog",
        }
    }
}

/// How a board's sprints are estimated, as far as story point totals go.
#[derive(Debug, Clone)]
pub struct SprintEstimation {
    pub source: EstimationSource,
    /// The estimation field's display name, when Jira reports one.
    pub field_name: Option<String>,
    pub points: PointFields,
}

/// The fields a sprint's story points are read from.
#[derive(Debug, Clone)]
pub enum PointFields {
    /// One or more fields; several agree when every one that holds a value
    /// holds the same value.
    Read(Vec<String>),
    /// The board estimates with something other than story points, or the
    /// site has no story points field. Carries the reason.
    Unavailable(String),
}

/// One page of the Agile API's issue listing for a sprint on a board.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgileIssuePage {
    pub issues: Vec<Issue>,
    #[serde(default)]
    pub total: Option<usize>,
}

/// Paginated sprint response from the Agile API.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SprintSearchResponse {
    pub values: Vec<Sprint>,
    pub is_last: bool,
    #[serde(default)]
    pub start_at: usize,
}

/// A Jira field (system or custom).
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Field {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub custom: bool,
    pub schema: Option<FieldSchema>,
}

/// The schema of a field, describing its type.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct FieldSchema {
    #[serde(rename = "type")]
    pub field_type: String,
    pub items: Option<String>,
    pub system: Option<String>,
    pub custom: Option<String>,
}

/// Jira project.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Project {
    pub id: String,
    pub key: String,
    pub name: String,
    #[serde(rename = "projectTypeKey")]
    pub project_type: Option<String>,
}

/// Response from the paginated project search endpoint.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSearchResponse {
    pub values: Vec<Project>,
    pub total: usize,
    #[serde(default)]
    pub start_at: usize,
    pub is_last: bool,
}

/// A single issue transition (workflow action).
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Transition {
    pub id: String,
    pub name: String,
    /// The status this transition leads to, including its workflow category.
    pub to: Option<TransitionTo>,
    /// The transition screen's fields, keyed by field ID (requested with
    /// `expand=transitions.fields`). Empty when the transition has no screen;
    /// absent when Jira did not report them.
    #[serde(default, skip_serializing)]
    pub fields: Option<std::collections::BTreeMap<String, serde_json::Value>>,
}

impl Transition {
    /// The screen fields that need a value from you: required and without a
    /// default, as `(id, name)`. Empty when the screen asks for nothing or
    /// Jira did not report it. The issue may already have some of them set.
    pub fn required_inputs(&self) -> Vec<(&str, &str)> {
        self.fields
            .iter()
            .flatten()
            .filter(|(_, field)| field["required"] == true && field["hasDefaultValue"] != true)
            .map(|(id, field)| (id.as_str(), field["name"].as_str().unwrap_or(id)))
            .collect()
    }
}

/// The target status of a transition.
#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct TransitionTo {
    pub name: String,
    pub status_category: Option<StatusCategory>,
}

/// Workflow category for a status (e.g. "new", "indeterminate", "done").
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct StatusCategory {
    pub key: String,
    pub name: String,
}

/// Raw page from the Jira Cloud `/rest/api/3/search/jql` endpoint.
///
/// Cursor-based. `is_last` is authoritative for end-of-results;
/// `next_page_token` may be absent or null on the final page.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchJqlPage {
    pub issues: Vec<Issue>,
    #[serde(default)]
    pub is_last: bool,
    #[serde(default)]
    pub next_page_token: Option<String>,
}

/// Lightweight page response used when walking the cursor forward with
/// `fields=["id"]`. The returned issue objects then lack a `fields`
/// sub-object, so the regular `Issue` deserialization would fail - we only
/// need the issue count and the next cursor here.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchJqlSkipPage {
    /// Required, like the field of the same name on `SearchJqlPage`. The count
    /// is what advances the cursor towards the requested offset, so an absent
    /// array read as a page of zero would end the walk and report the results
    /// so far as complete.
    pub issues: Vec<serde_json::Value>,
    #[serde(default)]
    pub is_last: bool,
    #[serde(default)]
    pub next_page_token: Option<String>,
}

/// Response from the Jira search endpoint.
///
/// `total` is `None` on Jira Cloud (API v3): the new `/search/jql` endpoint
/// no longer returns an exact total. `is_last` is authoritative - use it to
/// decide whether more pages exist.
#[derive(Debug, Deserialize, Serialize)]
pub struct SearchResponse {
    pub issues: Vec<Issue>,
    pub total: Option<usize>,
    #[serde(rename = "startAt")]
    pub start_at: usize,
    #[serde(rename = "maxResults")]
    pub max_results: usize,
    #[serde(rename = "isLast", default)]
    pub is_last: bool,
}

/// Response from the transitions endpoint.
#[derive(Debug, Deserialize, Serialize)]
pub struct TransitionsResponse {
    pub transitions: Vec<Transition>,
}

/// A single worklog entry on an issue.
#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct WorklogEntry {
    pub id: String,
    pub author: UserField,
    pub time_spent: String,
    pub time_spent_seconds: u64,
    pub started: String,
    pub created: String,
}

/// Response from creating an issue.
#[derive(Debug, Deserialize, Serialize)]
pub struct CreateIssueResponse {
    pub id: String,
    pub key: String,
    #[serde(rename = "self")]
    pub url: String,
}

/// Current authenticated user.
///
/// Jira Cloud (API v3) identifies users by `accountId`.
/// Jira Data Center / Server (API v2) identifies users by `name` (username).
/// Both forms deserialize into `account_id` so callers can use it uniformly.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Myself {
    /// Cloud: `accountId`. DC/Server: `name` (username).
    #[serde(alias = "name")]
    pub account_id: String,
    pub display_name: String,
    /// Absent when the account's email is private, which Jira Cloud applies by
    /// default. A missing field deserializes to `None`, never an empty string.
    pub email_address: Option<String>,
}

/// Fields for creating a new issue.
///
/// `project_key`, `issue_type`, and `summary` are required by the Jira API.
/// All other fields are optional; pass `None` to omit them from the create payload.
pub struct IssueDraft<'a> {
    pub project_key: &'a str,
    pub issue_type: &'a str,
    pub summary: &'a str,
    pub description: Option<&'a str>,
    pub priority: Option<&'a str>,
    pub labels: Option<&'a [&'a str]>,
    pub components: Option<&'a [&'a str]>,
    pub fix_versions: Option<&'a [&'a str]>,
    /// None keeps Jira's default; Some(None) creates an unassigned issue.
    pub assignee: Option<Option<&'a str>>,
    pub parent: Option<&'a str>,
    /// Epic membership, resolved using project metadata (not a subtask parent).
    pub epic: Option<&'a str>,
}

/// Fields to update on an existing issue.
///
/// All fields are optional. `components`, `fix_versions`, and `labels` are three-state:
/// `None` leaves the field untouched, `Some(&[])` clears it, `Some(&[..])` replaces it.
/// `assignee` is also three-state: `None` = untouched, `Some(None)` = unassign, `Some(Some(id))` = set.
#[derive(Default)]
pub struct IssueUpdate<'a> {
    pub summary: Option<&'a str>,
    pub description: Option<&'a str>,
    pub priority: Option<&'a str>,
    /// Issue type name or ID to switch to, within the same hierarchy level.
    pub issue_type: Option<&'a str>,
    pub epic: Option<&'a str>,
    /// Remove epic membership; conflicts with `epic`.
    pub clear_epic: bool,
    pub components: Option<&'a [&'a str]>,
    pub fix_versions: Option<&'a [&'a str]>,
    pub labels: Option<&'a [&'a str]>,
    /// Three-state assignee:
    /// - `None` - leave untouched (assignee key absent from PUT body)
    /// - `Some(None)` - unassign (PUT sends `"assignee": null`)
    /// - `Some(Some(id))` - set to account ID (PUT sends `{"accountId": id}` on v3, `{"name": id}` on v2)
    ///
    /// Sentinels (`"none"`, `"me"`) are CLI-layer concepts only. By the time
    /// a value reaches `IssueUpdate.assignee` it must already be resolved:
    /// `"me"` → resolved account ID, `"none"` → `Some(None)`.
    pub assignee: Option<Option<&'a str>>,
}

/// Build an Atlassian Document Format document from plain text.
///
/// Each newline-separated line becomes a separate ADF paragraph node.
/// Blank lines produce empty paragraphs (no content array items), which is the
/// correct ADF representation accepted by Jira Cloud.
pub fn text_to_adf(text: &str) -> serde_json::Value {
    let paragraphs: Vec<serde_json::Value> = text
        .split('\n')
        .map(|line| {
            if line.is_empty() {
                serde_json::json!({ "type": "paragraph", "content": [] })
            } else {
                serde_json::json!({
                    "type": "paragraph",
                    "content": [{"type": "text", "text": line}]
                })
            }
        })
        .collect();

    serde_json::json!({
        "type": "doc",
        "version": 1,
        "content": paragraphs
    })
}

/// Extract plain text from an ADF node or a plain string value.
///
/// API v2 (Jira Data Center / Server) returns descriptions and comment bodies
/// as plain JSON strings. API v3 (Jira Cloud) uses Atlassian Document Format.
/// Both forms are handled here so the same display path works for both versions.
pub fn extract_adf_text(node: &serde_json::Value) -> String {
    if let Some(s) = node.as_str() {
        return s.to_string();
    }
    let mut buf = String::new();
    collect_text(node, &mut buf);
    buf.trim().to_string()
}

fn collect_text(node: &serde_json::Value, buf: &mut String) {
    let node_type = node.get("type").and_then(|v| v.as_str()).unwrap_or("");

    if node_type == "text" {
        if let Some(text) = node.get("text").and_then(|v| v.as_str()) {
            buf.push_str(text);
        }
        return;
    }

    if node_type == "hardBreak" {
        buf.push('\n');
        return;
    }

    if let Some(content) = node.get("content").and_then(|v| v.as_array()) {
        for child in content {
            collect_text(child, buf);
        }
    }

    // Block-level nodes get a trailing newline
    if matches!(
        node_type,
        "paragraph"
            | "heading"
            | "bulletList"
            | "orderedList"
            | "listItem"
            | "codeBlock"
            | "blockquote"
            | "rule"
    ) && !buf.ends_with('\n')
    {
        buf.push('\n');
    }
}

/// Escape a value for use inside a JQL double-quoted string literal.
///
/// JQL escapes double quotes as `\"` inside a quoted string.
pub fn escape_jql(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Read an attachment ID as a string: the `attachment/{id}` endpoint reports it
/// as a number, the `attachment` field of an issue reports it as a string.
fn attachment_id<'de, D: serde::Deserializer<'de>>(de: D) -> Result<String, D::Error> {
    match serde_json::Value::deserialize(de)? {
        serde_json::Value::String(s) => Ok(s),
        serde_json::Value::Number(n) => Ok(n.to_string()),
        other => Err(serde::de::Error::custom(format!(
            "expected attachment id as string or number, got {other}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_simple_paragraph() {
        let doc = serde_json::json!({
            "type": "doc",
            "version": 1,
            "content": [{"type": "paragraph", "content": [{"type": "text", "text": "Hello world"}]}]
        });
        assert_eq!(extract_adf_text(&doc), "Hello world");
    }

    #[test]
    fn extract_multiple_paragraphs() {
        let doc = serde_json::json!({
            "type": "doc",
            "version": 1,
            "content": [
                {"type": "paragraph", "content": [{"type": "text", "text": "First"}]},
                {"type": "paragraph", "content": [{"type": "text", "text": "Second"}]}
            ]
        });
        let text = extract_adf_text(&doc);
        assert!(text.contains("First"));
        assert!(text.contains("Second"));
    }

    #[test]
    fn text_to_adf_preserves_newlines() {
        let original = "Line one\nLine two\nLine three";
        let adf = text_to_adf(original);
        let extracted = extract_adf_text(&adf);
        assert!(extracted.contains("Line one"));
        assert!(extracted.contains("Line two"));
        assert!(extracted.contains("Line three"));
    }

    #[test]
    fn text_to_adf_single_line_roundtrip() {
        let original = "My description text";
        let adf = text_to_adf(original);
        let extracted = extract_adf_text(&adf);
        assert_eq!(extracted, original);
    }

    #[test]
    fn text_to_adf_blank_line_produces_empty_paragraph() {
        let adf = text_to_adf("First\n\nThird");
        let content = adf["content"].as_array().unwrap();
        assert_eq!(content.len(), 3);
        // The blank middle line must produce an empty content array, not a text node
        // with an empty string - the latter is rejected by some Jira Cloud instances.
        let blank_paragraph = &content[1];
        assert_eq!(blank_paragraph["type"], "paragraph");
        let blank_content = blank_paragraph["content"].as_array().unwrap();
        assert!(blank_content.is_empty());
    }

    #[test]
    fn escape_jql_double_quotes() {
        assert_eq!(escape_jql(r#"say "hello""#), r#"say \"hello\""#);
    }

    #[test]
    fn escape_jql_clean_input() {
        assert_eq!(escape_jql("In Progress"), "In Progress");
    }

    #[test]
    fn escape_jql_backslash() {
        assert_eq!(escape_jql(r"foo\bar"), r"foo\\bar");
    }
}
